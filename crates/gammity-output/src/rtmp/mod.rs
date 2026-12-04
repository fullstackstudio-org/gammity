//! RTMP output (AD-24, AD-69): publishes the stream to an RTMP(S) server (YouTube, Twitch,
//! another gammity) as H.264/H.265 and AAC (`push` mode), or serves it to players of the RTMP
//! server of gammity (`listener` mode, see [`play`]).
//!
//! Push mode:
//!
//! - One TCP connection per output (TLS for `rtmps://`, through rustls with the platform
//!   verifier), one publish on it. The stream is converted from TS to FLV tags by
//!   [`convert::Converter`]; the connection starts with `@setDataFrame`/`onMetaData`, the
//!   sequence headers and a keyframe, and a new sequence header follows whenever the codec
//!   configuration changes (an input switch).
//! - A stream with codecs RTMP cannot carry (MPEG-2 video, MP2, AC-3, ...) gives the status
//!   `unsupported_codec` and no connection (an open one is closed); the output keeps reading
//!   the stream and connects when the codecs fit.
//! - A lost or refused connection is retried after `reconnect_s`, doubling up to 30 s, and
//!   starts again from a keyframe. The retry log follows the usual repetition rule.
//! - Sending never blocks the bus: the output reads its own copy of the bus, bytes that the
//!   socket does not take wait in a buffer of at most [`MAX_PENDING`], and a peer that takes
//!   nothing for [`SLOW_STALL`] or lets the buffer fill is a slow consumer: the connection
//!   is closed and opened again.
//! - The stream key never appears in a log line, a status or an error: logs name the server
//!   and application (`rtmp://host/app`), and text that comes back from the server is cleaned
//!   of the stream name.
//!
//! Both modes convert with the same [`convert::Converter`] (one tag builder); with
//! `ad_markers` it also turns SCTE-35 cues into `onCuePoint` data messages.

pub(crate) mod convert;
mod play;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_config::model::{RtmpAdMarkers, RtmpOutput, RtmpOutputMode};
use gammity_core::gate::SESSION_STOP;
use gammity_core::repeat::RepeatedFailure;
use gammity_core::rtmp_play::RtmpPlayRegistry;
use gammity_core::stats::Counter;
use gammity_core::{
    AddressGuard, Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputId,
    OutputResolveGate, OutputResolveKind, OutputResolveOutcome, OutputStatus, ResolveReport,
    SessionRegistry, StreamId,
};
use gammity_rtmp::{ClientConfig, ClientRole, ClientSession, RtmpUrl, SessionEvent, VideoCodec};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::MissedTickBehavior;

use self::convert::{Converter, Readiness, Tag};
use crate::OutputBuildError;
use crate::resolve::{Asked, CallerResolving, PushBinding, allowed_addrs};

/// Longest TCP connect and TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait from the first byte sent to the start of the publish.
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest wait between two attempts, unless `reconnect_s` is larger.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Most bytes that may wait for the socket (about 4 s of a 8 Mbit/s stream).
pub(crate) const MAX_PENDING: usize = 4 << 20;
/// Longest the socket may take nothing while bytes wait.
pub(crate) const SLOW_STALL: Duration = Duration::from_secs(5);
/// How often the slow-consumer rule is checked.
const TICK: Duration = Duration::from_secs(1);
/// Size of the read buffer (the server only sends small control messages).
const READ_BUF: usize = 16 * 1024;

/// Counters of an RTMP output; they survive restarts of the output.
#[derive(Debug, Default)]
pub struct RtmpOutputStats {
    /// Connection attempts, successful or not.
    pub attempts: Counter,
    /// Connections that reached the start of the publish.
    pub connections: Counter,
    /// Connections that were made again after a lost one (`connections` minus the first).
    pub reconnects: Counter,
    /// Connections lost or closed because of a failure.
    pub disconnects: Counter,
    /// Connections closed because the peer did not take the data.
    pub slow_disconnects: Counter,
    /// Bytes written to the connection (RTMP messages, protocol overhead included).
    pub bytes: Counter,
    /// Video frames sent.
    pub video_frames: Counter,
    /// Audio frames sent.
    pub audio_frames: Counter,
    /// Sequence headers sent.
    pub sequence_headers: Counter,
    /// 1 while the stream has codecs RTMP cannot carry (gauge).
    pub unsupported: Counter,
    /// Listener mode: players that started playing.
    pub players: Counter,
    /// Listener mode: players connected right now (gauge).
    pub connected: Counter,
    /// SCTE-35 cue points sent (to the server, or to the players).
    pub cue_points: Counter,
    last_error: Mutex<Option<String>>,
    resolve: Mutex<Option<Arc<ResolveReport>>>,
}

impl RtmpOutputStats {
    /// The `output.resolve` state of an output bound to a hook (`resolve`), for the status.
    #[must_use]
    pub fn resolve_report(&self) -> Option<Arc<ResolveReport>> {
        self.resolve
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Why the last attempt or connection failed (the key is not in it).
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_error(&self, reason: &str) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason.to_owned());
    }
}

/// Creates RTMP outputs from an [`RtmpOutput`] of stream `stream_id`.
///
/// Keep a clone of [`RtmpOutputFactory::stats`] to read the counters.
#[derive(Debug, Clone)]
pub struct RtmpOutputFactory {
    cfg: RtmpOutput,
    /// Push mode: the target.
    url: Option<RtmpUrl>,
    /// Listener mode: the play name.
    play_name: String,
    /// Listener mode: where the play name is registered and the sessions are recorded.
    play: Option<(RtmpPlayRegistry, SessionRegistry)>,
    stream: StreamId,
    output: OutputId,
    stats: Arc<RtmpOutputStats>,
    /// The hook binding of a push output with `resolve` (see [`Self::with_resolve`]).
    binding: Option<Arc<PushBinding>>,
}

impl RtmpOutputFactory {
    /// Validates the output configuration and builds the factory. A listener output also
    /// needs [`RtmpOutputFactory::with_play`].
    pub fn new(stream_id: &str, cfg: &RtmpOutput) -> Result<Self, OutputBuildError> {
        // An output bound to a rendition of a stream transcoded inline runs on the part
        // (`tv~sd`, AD-75); its default play name is the stream the operator configured, as
        // validation counts it, so no internal id reaches a URL.
        let play_name = cfg
            .play_name(gammity_config::inline::owner_id(stream_id))
            .to_owned();
        let url = match cfg.mode {
            RtmpOutputMode::Listener => {
                let name = play_name.as_str();
                if name.is_empty() || name.contains(['/', '?', '&']) {
                    return Err(OutputBuildError::Invalid(format!(
                        "invalid RTMP play name {name:?}"
                    )));
                }
                None
            }
            RtmpOutputMode::Push => {
                let url = RtmpUrl::parse(&cfg.url)
                    .map_err(|e| OutputBuildError::Invalid(format!("RTMP url: {e}")))?;
                match (&cfg.key, &url.stream) {
                    (Some(_), Some(_)) => {
                        return Err(OutputBuildError::Invalid(
                            "RTMP url must not name the stream when `key` is set".into(),
                        ));
                    }
                    (None, None) => {
                        return Err(OutputBuildError::Invalid(
                            "RTMP output needs a `key` or a stream name in the url".into(),
                        ));
                    }
                    _ => {}
                }
                if url.tls {
                    install_crypto_provider();
                }
                Some(url)
            }
        };
        Ok(Self {
            cfg: cfg.clone(),
            url,
            play_name,
            play: None,
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            stats: Arc::new(RtmpOutputStats::default()),
            binding: None,
        })
    }

    /// Binds a push output to its `resolve` hook (`output.resolve`) through `gate`: every
    /// connection attempt asks for the address and the stream key. Nothing without `resolve`
    /// (or in listener mode).
    #[must_use]
    pub fn with_resolve(mut self, gate: &OutputResolveGate) -> Self {
        self.binding = self
            .cfg
            .resolve
            .as_ref()
            .filter(|_| self.url.is_some())
            .map(|r| {
                PushBinding::new(
                    gate,
                    self.stream.as_str(),
                    self.output.as_str(),
                    r,
                    OutputResolveKind::Rtmp,
                    &self.cfg.url,
                )
            });
        *self
            .stats
            .resolve
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            self.binding.as_ref().map(|b| b.report());
        self
    }

    /// Listener mode: registers the play name in `registry` while the output runs and
    /// records the players in `sessions`.
    #[must_use]
    pub fn with_play(mut self, registry: RtmpPlayRegistry, sessions: SessionRegistry) -> Self {
        self.play = Some((registry, sessions));
        self
    }

    /// Counters shared by every output this factory creates.
    pub fn stats(&self) -> Arc<RtmpOutputStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for RtmpOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        let cues = self.cfg.ad_markers == RtmpAdMarkers::CuePoint;
        let Some(target) = &self.url else {
            let Some((registry, sessions)) = &self.play else {
                return Err(OutputError::Other(
                    "the RTMP server is not available for a listener output".into(),
                ));
            };
            return Ok(Box::new(play::PlayTask {
                name: self.play_name.clone(),
                max_clients: self.cfg.max_clients.map(|n| n as usize),
                cues,
                registry: registry.clone(),
                sessions: sessions.clone(),
                stream: self.stream.clone(),
                output: self.output.clone(),
                stats: Arc::clone(&self.stats),
            }));
        };
        // The key is resolved on every (re)start, so a changed environment variable is
        // picked up at the next restart.
        let stream_name = match &self.cfg.key {
            Some(key) => key
                .resolve()
                .map_err(|e| OutputError::Other(format!("key: {e}")))?
                .into_owned(),
            None => target.stream.clone().unwrap_or_default(),
        };
        let mut url = target.clone();
        url.stream = Some(stream_name);
        Ok(Box::new(RtmpOutputTask {
            url,
            cues,
            base_delay: Duration::from_secs(u64::from(self.cfg.reconnect_s.max(1))),
            stream: self.stream.clone(),
            output: self.output.clone(),
            stats: Arc::clone(&self.stats),
            binding: self.binding.clone(),
        }))
    }
}

/// reqwest-free: rustls needs a process-wide provider only when none is installed yet.
/// The error for a server whose `connect` reply names its video codecs without `codec`.
fn not_accepted(codec: VideoCodec, names: &[String]) -> String {
    format!(
        "the RTMP server does not accept {} ({}) video: its connect reply lists {}",
        codec.name(),
        codec.fourcc_str(),
        if names.is_empty() {
            "no video codecs".to_owned()
        } else {
            names.join(", ")
        }
    )
}

fn install_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Err means another component installed a provider first, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[derive(Debug)]
struct RtmpOutputTask {
    /// The target; its `stream` holds the stream name with the key: never log it.
    url: RtmpUrl,
    /// Send SCTE-35 cues as `onCuePoint`.
    cues: bool,
    base_delay: Duration,
    stream: StreamId,
    output: OutputId,
    stats: Arc<RtmpOutputStats>,
    binding: Option<Arc<PushBinding>>,
}

/// Where one connection attempt goes.
#[derive(Debug)]
struct Target {
    /// The server, application and stream name (with the key: never log it).
    url: RtmpUrl,
    /// Set for an answer of the hook: the addresses its guard allows are the only ones
    /// connected to.
    guard: Option<AddressGuard>,
}

/// Why an attempt failed before the publish started.
struct Failed {
    reason: String,
    /// The server refused the `connect` or the `publish`: the credentials may be stale.
    refused: bool,
}

impl From<String> for Failed {
    fn from(reason: String) -> Self {
        Self {
            reason,
            refused: false,
        }
    }
}

/// A byte stream to the server: TCP or TLS over TCP.
trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// How a stretch of waiting or publishing ended.
enum End {
    /// Cancelled or the stream stopped: the output ends.
    Stop,
    /// The stream has codecs RTMP cannot carry; the output goes back to waiting.
    Unsupported,
    /// The connection was lost; `carried` tells whether it delivered frames.
    Lost { reason: String, carried: bool },
    /// The server stopped the publish (`onStatus` rejected): like `Lost`, and the key may be
    /// stale.
    Refused { reason: String, carried: bool },
    /// The send gate stayed closed for [`SESSION_STOP`]: the publish was ended on purpose.
    Gated,
}

#[async_trait]
impl Output for RtmpOutputTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let mut conv = Converter::new().with_cues(self.cues);
        let mut delay = self.base_delay;
        let mut repeated = RepeatedFailure::new();
        let mut connected_before = false;
        // The server and application, for logs (a resolved destination is never shown).
        let label = self.url.tc_url();
        let mut resolving = self
            .binding
            .as_ref()
            .map(|b| CallerResolving::new(Arc::clone(b)));
        loop {
            if !self.wait_for_stream(&mut ctx, &mut conv).await {
                return Ok(());
            }
            // Publish only while the send gate is open (task 15.7): a node waiting for its
            // cluster fence never holds a second publish ("already publishing").
            if !ctx.may_send() {
                ctx.set_status(OutputStatus::Idle);
                let gate = ctx.gate.clone();
                loop {
                    tokio::select! {
                        biased;
                        () = gate.opened() => break,
                        ev = ctx.next() => if matches!(ev, OutputEvent::Closed | OutputEvent::Cancelled) {
                            return Ok(());
                        },
                    }
                }
            }
            ctx.set_status(OutputStatus::Starting);
            // `output.resolve`: the hook decides where the next attempt goes.
            let target = match resolving.as_mut() {
                None => Ok(Target {
                    url: self.url.clone(),
                    guard: None,
                }),
                Some(r) => match r.next(&ctx.cancel, &ctx.gate).await {
                    Asked::Cancelled => return Ok(()),
                    // The gate closed meanwhile: wait for it again, nothing was used.
                    Asked::Gated => continue,
                    Asked::Outcome(outcome) => self.target_for(outcome),
                },
            };
            self.stats.attempts.inc();
            let codec = conv.video_codec();
            let attempt = match target {
                Err(reason) => Err(Failed::from(reason)),
                Ok(target) => tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => return Ok(()),
                    r = self.connect(&target, codec) => r.map(|(io, session)| (io, session, target.url)),
                },
            };
            let mut carried_data = false;
            let mut refused = false;
            let reason = match attempt {
                Ok((io, session, url)) => {
                    tracing::info!(stream = %self.stream, output = %self.output, "RTMP output publishing to {label}");
                    self.stats.connections.inc();
                    if connected_before {
                        self.stats.reconnects.inc();
                    }
                    connected_before = true;
                    ctx.set_status(OutputStatus::Running);
                    match self
                        .publish(io, session, codec, &url, &mut ctx, &mut conv)
                        .await
                    {
                        End::Stop => return Ok(()),
                        End::Unsupported => continue,
                        End::Gated => {
                            tracing::info!(stream = %self.stream, output = %self.output, "RTMP output to {label} closed: the cluster fence closed its gate");
                            continue;
                        }
                        End::Lost { reason, carried } => {
                            self.stats.disconnects.inc();
                            carried_data = carried;
                            if carried {
                                delay = self.base_delay;
                                repeated.clear();
                            }
                            reason
                        }
                        End::Refused { reason, carried } => {
                            self.stats.disconnects.inc();
                            carried_data = carried;
                            refused = true;
                            if carried {
                                delay = self.base_delay;
                                repeated.clear();
                            }
                            reason
                        }
                    }
                }
                Err(failed) => {
                    refused = failed.refused;
                    failed.reason
                }
            };
            if let Some(r) = resolving.as_mut() {
                // A refusal by the server has no status of its own.
                r.ended(carried_data, refused.then_some(0));
            }
            self.stats.set_error(&reason);
            if repeated.is_new(&reason) {
                tracing::warn!(stream = %self.stream, output = %self.output, "RTMP output to {label} lost ({reason}), retrying in {delay:?}");
            } else {
                tracing::debug!(stream = %self.stream, output = %self.output, "RTMP output to {label} still unavailable ({reason}), retrying in {delay:?}");
            }
            ctx.set_status(OutputStatus::Failed { reason });
            // The stream goes on while we wait; keep the converter current but send nothing.
            let wait = tokio::time::sleep(delay);
            tokio::pin!(wait);
            let mut sink = Vec::new();
            conv.idle();
            loop {
                tokio::select! {
                    biased;
                    () = &mut wait => break,
                    ev = ctx.next() => match ev {
                        OutputEvent::Chunk(chunk) => {
                            conv.push(chunk.data(), &mut sink);
                            sink.clear();
                        }
                        OutputEvent::Lagged(_) => {}
                        OutputEvent::Closed | OutputEvent::Cancelled => return Ok(()),
                    },
                }
            }
            delay = (delay * 2).min(MAX_BACKOFF.max(self.base_delay));
        }
    }
}

impl RtmpOutputTask {
    /// The target of the next attempt for what the hook answered: its `url` (the configured
    /// one without) and its `key` as the stream name. Without a `key` the answer's own url
    /// names the stream; failing that the configured stream name stays, but only on the
    /// configured host (`same_host`): another host never gets it.
    fn target_for(&self, outcome: OutputResolveOutcome) -> Result<Target, String> {
        let t = match outcome {
            OutputResolveOutcome::Configured => {
                return Ok(Target {
                    url: self.url.clone(),
                    guard: None,
                });
            }
            OutputResolveOutcome::Unavailable { reason } => return Err(reason),
            OutputResolveOutcome::Resolved(t) => t,
        };
        let (mut url, own_stream) = match &t.url {
            Some(raw) => {
                let url = RtmpUrl::parse(raw)
                    .map_err(|_| "the hook gave an invalid address".to_owned())?;
                let stream = url.stream.clone();
                (url, stream)
            }
            None => (self.url.clone(), None),
        };
        let name = t
            .key
            .clone()
            .or(own_stream)
            .or_else(|| {
                // The configured key only with the configured host.
                (t.url.is_none() || t.same_host)
                    .then(|| self.url.stream.clone())
                    .flatten()
            })
            .filter(|n| !n.is_empty());
        let Some(name) = name else {
            return Err("the hook gave no stream key".to_owned());
        };
        url.stream = Some(name);
        Ok(Target {
            url,
            guard: Some(t.guard),
        })
    }

    /// Reads the stream until it has codecs RTMP can carry. Returns false when the output
    /// has to end.
    async fn wait_for_stream(&self, ctx: &mut OutputCtx, conv: &mut Converter) -> bool {
        let mut sink = Vec::new();
        conv.idle();
        loop {
            match conv.readiness() {
                Readiness::Supported => {
                    self.stats.unsupported.set(0);
                    return true;
                }
                Readiness::Unsupported(reason) => {
                    self.stats.unsupported.set(1);
                    ctx.set_status(OutputStatus::UnsupportedCodec {
                        reason: reason.clone(),
                    });
                }
                Readiness::Unknown => {
                    self.stats.unsupported.set(0);
                    ctx.set_status(OutputStatus::Starting);
                }
            }
            match ctx.next().await {
                OutputEvent::Chunk(chunk) => {
                    conv.push(chunk.data(), &mut sink);
                    sink.clear();
                }
                OutputEvent::Lagged(_) => {}
                OutputEvent::Closed | OutputEvent::Cancelled => return false,
            }
        }
    }

    /// Opens the connection and runs the handshake, `connect`, `createStream` and `publish`.
    /// Connects and starts the publish. For video that needs enhanced RTMP (H.265, AV1) the
    /// `connect` announces the codec (`fourCcList`, `videoFourCcInfoMap`); a server whose
    /// reply names its codecs without this one is refused with a clear error. A server that
    /// names none (most servers that predate enhanced RTMP) is tried anyway.
    async fn connect(
        &self,
        target: &Target,
        codec: Option<VideoCodec>,
    ) -> Result<(Box<dyn Io>, ClientSession), Failed> {
        let url = &target.url;
        let open = async {
            match target.guard {
                // A resolved target: only the addresses its guard allows.
                Some(guard) => {
                    let addrs = allowed_addrs(&url.host, url.port, guard)
                        .await
                        .map_err(std::io::Error::other)?;
                    TcpStream::connect(&addrs[..]).await
                }
                None => TcpStream::connect((url.host.as_str(), url.port)).await,
            }
        };
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, open)
            .await
            .map_err(|_| format!("connect timed out after {CONNECT_TIMEOUT:?}"))?
            .map_err(|e| format!("connect failed: {e}"))?;
        let _ = tcp.set_nodelay(true);
        let mut io: Box<dyn Io> = if url.tls {
            use rustls_platform_verifier::ConfigVerifierExt as _;
            let config = rustls::ClientConfig::with_platform_verifier()
                .map_err(|e| format!("TLS setup: {e}"))?;
            let name = rustls::pki_types::ServerName::try_from(url.host.clone())
                .map_err(|_| format!("invalid TLS server name {:?}", url.host))?;
            let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
            let tls = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(name, tcp))
                .await
                .map_err(|_| "TLS handshake timed out".to_owned())?
                .map_err(|e| format!("TLS handshake failed: {e}"))?;
            Box::new(tls)
        } else {
            Box::new(tcp)
        };
        let mut config = ClientConfig::from_url(url, ClientRole::Publish)
            .map_err(|e| format!("RTMP url: {e}"))?;
        let enhanced = codec.filter(|c| *c != VideoCodec::Avc);
        if let Some(c) = enhanced {
            config.video_fourccs = vec![c.fourcc_str().to_owned()];
        }
        let mut session = ClientSession::new(config).map_err(|e| format!("RTMP session: {e}"))?;
        let mut buf = vec![0u8; READ_BUF];
        let setup = async {
            loop {
                let out = session.take_output();
                if !out.is_empty() {
                    io.write_all(&out)
                        .await
                        .map_err(|e| Failed::from(format!("write failed: {e}")))?;
                }
                while let Some(event) = session.poll_event() {
                    match event {
                        SessionEvent::Connected => {
                            if let (Some(c), Some(server)) =
                                (enhanced, session.server_video_codecs())
                                && !server.accepts(c.fourcc_str())
                            {
                                return Err(Failed::from(clean(
                                    url.stream.as_deref(),
                                    &not_accepted(c, &server.names()),
                                )));
                            }
                        }
                        SessionEvent::Publishing { .. } => return Ok(()),
                        SessionEvent::Rejected { status } => {
                            let mut reason = format!(
                                "the server refused: {} {}",
                                status.code, status.description
                            );
                            if let Some(c) = enhanced {
                                reason.push_str(&format!(
                                    " (the stream is {} over enhanced RTMP, which the server may \
                                     not accept)",
                                    c.name()
                                ));
                            }
                            return Err(Failed {
                                reason: clean(url.stream.as_deref(), &reason),
                                refused: true,
                            });
                        }
                        _ => {}
                    }
                }
                let n = io
                    .read(&mut buf)
                    .await
                    .map_err(|e| Failed::from(format!("read failed: {e}")))?;
                if n == 0 {
                    return Err(Failed::from(
                        "connection closed during the handshake".to_owned(),
                    ));
                }
                session
                    .push(&buf[..n])
                    .map_err(|e| Failed::from(format!("protocol error: {e}")))?;
            }
        };
        tokio::time::timeout(SETUP_TIMEOUT, setup)
            .await
            .map_err(|_| {
                Failed::from("the server did not start the publish in time".to_owned())
            })??;
        Ok((io, session))
    }

    /// Sends the stream over one connection until it ends.
    async fn publish(
        &self,
        io: Box<dyn Io>,
        mut session: ClientSession,
        codec: Option<VideoCodec>,
        url: &RtmpUrl,
        ctx: &mut OutputCtx,
        conv: &mut Converter,
    ) -> End {
        let stats = &self.stats;
        let (mut rd, mut wr) = tokio::io::split(io);
        let mut rbuf = vec![0u8; READ_BUF];
        let mut pending: Vec<u8> = session.take_output();
        let mut last_progress = Instant::now();
        let mut tags: Vec<Tag> = Vec::new();
        let mut carried = false;
        let mut counted = (conv.video_frames, conv.audio_frames, conv.sequence_headers);
        let frames_before = counted.0 + counted.1;
        // Start over: metadata, sequence headers, keyframe; time stamps from zero.
        conv.restart();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let gate = ctx.gate.clone();
        // Made once: the other branches of the loop must not restart its clock.
        let gated = gate.closed_for(SESSION_STOP);
        tokio::pin!(gated);
        let end = 'conn: loop {
            tokio::select! {
                biased;
                () = &mut gated => break End::Gated,
                r = rd.read(&mut rbuf) => match r {
                    Ok(0) => break End::Lost { reason: "connection closed by the server".into(), carried },
                    Ok(n) => {
                        if let Err(e) = session.push(&rbuf[..n]) {
                            break End::Lost { reason: format!("protocol error: {e}"), carried };
                        }
                        while let Some(event) = session.poll_event() {
                            if let SessionEvent::Rejected { status } = event {
                                let reason = clean(url.stream.as_deref(), &format!("the server stopped the publish: {} {}", status.code, status.description));
                                break 'conn End::Refused { reason, carried };
                            }
                        }
                        enqueue(&mut pending, &session.take_output(), &mut last_progress);
                    }
                    Err(e) => break End::Lost { reason: format!("read failed: {e}"), carried },
                },
                // Bytes leave only while the send gate is open.
                w = wr.write(&pending), if !pending.is_empty() && gate.is_open() => match w {
                    Ok(0) => break End::Lost { reason: "connection closed".into(), carried },
                    Ok(n) => {
                        pending.drain(..n);
                        stats.bytes.add(n as u64);
                        last_progress = Instant::now();
                    }
                    Err(e) => break End::Lost { reason: format!("write failed: {e}"), carried },
                },
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => {
                        conv.push(chunk.data(), &mut tags);
                        if let Readiness::Unsupported(reason) = conv.readiness() {
                            tracing::info!(stream = %self.stream, output = %self.output, "RTMP output stopped: {reason}");
                            break End::Unsupported;
                        }
                        let now = conv.video_codec();
                        if now != codec && now.is_some_and(|c| c != VideoCodec::Avc) {
                            // Another enhanced codec than the connect announced: connect
                            // again so the server can accept or refuse it.
                            tracing::info!(stream = %self.stream, output = %self.output, "RTMP output reconnects: the video codec changed to {}", now.map_or("", VideoCodec::name));
                            break End::Unsupported;
                        }
                        if let Err(e) = send_tags(&mut session, &mut tags, stats) {
                            break End::Lost { reason: format!("protocol error: {e}"), carried };
                        }
                        enqueue(&mut pending, &session.take_output(), &mut last_progress);
                        carried = conv.video_frames + conv.audio_frames > frames_before;
                        counted = count(stats, conv, counted);
                        if pending.len() > MAX_PENDING {
                            stats.slow_disconnects.inc();
                            break End::Lost { reason: "peer too slow (send buffer full)".into(), carried };
                        }
                    }
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed | OutputEvent::Cancelled => break End::Stop,
                },
                _ = tick.tick() => {
                    if !pending.is_empty() && last_progress.elapsed() >= SLOW_STALL {
                        stats.slow_disconnects.inc();
                        break End::Lost { reason: "peer too slow (nothing taken for 5 s)".into(), carried };
                    }
                }
            }
        };
        // A polite end gets a moment to go out; a broken connection does not.
        if matches!(end, End::Stop | End::Unsupported) {
            let _ = session.close();
            pending.extend_from_slice(&session.take_output());
            let _ = tokio::time::timeout(Duration::from_millis(300), wr.write_all(&pending)).await;
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), wr.shutdown()).await;
        end
    }
}

/// Appends `data` to the bytes that wait for the socket; the clock of the slow-consumer rule
/// starts when the buffer was empty before.
fn enqueue(pending: &mut Vec<u8>, data: &[u8], last_progress: &mut Instant) {
    if pending.is_empty() && !data.is_empty() {
        *last_progress = Instant::now();
    }
    pending.extend_from_slice(data);
}

/// Text with the stream name and its query removed.
fn clean(stream: Option<&str>, text: &str) -> String {
    let mut out = text.to_owned();
    if let Some(stream) = stream.filter(|s| !s.is_empty()) {
        out = out.replace(stream, "***");
        if let (_, Some(query)) = gammity_rtmp::url::split_stream_name(stream)
            && !query.is_empty()
        {
            out = out.replace(query, "***");
        }
    }
    out
}

/// Queues the tags on the session.
fn send_tags(
    session: &mut ClientSession,
    tags: &mut Vec<Tag>,
    stats: &RtmpOutputStats,
) -> Result<(), gammity_rtmp::RtmpError> {
    for tag in tags.drain(..) {
        match tag {
            Tag::Metadata(value) => session.send_metadata(value)?,
            Tag::Video { ts, body } => session.send_video(ts, &body)?,
            Tag::Audio { ts, body } => session.send_audio(ts, &body)?,
            Tag::Cue { cue, .. } => {
                session.send_data(&cue.data(0))?;
                stats.cue_points.inc();
            }
        }
    }
    Ok(())
}

/// Adds what the converter did since `seen` to the counters.
fn count(stats: &RtmpOutputStats, conv: &Converter, seen: (u64, u64, u64)) -> (u64, u64, u64) {
    let now = (conv.video_frames, conv.audio_frames, conv.sequence_headers);
    stats.video_frames.add(now.0 - seen.0);
    stats.audio_frames.add(now.1 - seen.1);
    stats.sequence_headers.add(now.2 - seen.2);
    now
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn listener(extra: &serde_json::Value) -> RtmpOutput {
        let mut v = serde_json::json!({ "id": "p", "mode": "listener" });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    fn task(url: &str, key: Option<&str>) -> RtmpOutputTask {
        let mut cfg = serde_json::json!({ "id": "p", "url": url });
        if let Some(key) = key {
            cfg["key"] = key.into();
        }
        let cfg: RtmpOutput = serde_json::from_value(cfg).unwrap();
        let factory = RtmpOutputFactory::new("s", &cfg).unwrap();
        let mut url = factory.url.unwrap();
        url.stream =
            Some(key.map_or_else(|| url.stream.clone().unwrap_or_default(), str::to_owned));
        RtmpOutputTask {
            url,
            cues: false,
            base_delay: Duration::from_secs(1),
            stream: StreamId::new("s"),
            output: OutputId::new("p"),
            stats: Arc::default(),
            binding: None,
        }
    }

    fn answer(url: Option<&str>, key: Option<&str>, same_host: bool) -> OutputResolveOutcome {
        OutputResolveOutcome::Resolved(Arc::new(gammity_core::ResolvedPushTarget {
            url: url.map(str::to_owned),
            key: key.map(str::to_owned),
            streamid: None,
            passphrase: None,
            headers: Vec::new(),
            auth: None,
            valid_until: None,
            origin: gammity_core::TargetOrigin::Fresh,
            guard: AddressGuard::any(),
            same_host,
        }))
    }

    #[test]
    fn a_resolved_key_is_the_stream_name_and_the_configured_one_stays_on_its_host() {
        let t = task("rtmp://a.example.net/live", Some("configured"));
        let name = |o| t.target_for(o).unwrap().url.stream.unwrap();
        // The key replaces the stream name, `name?query` included.
        assert_eq!(name(answer(None, Some("k1?token=x"), true)), "k1?token=x");
        // Without a key the configured one is kept on the configured host...
        assert_eq!(name(answer(None, None, true)), "configured");
        assert_eq!(
            name(answer(Some("rtmp://a.example.net/other"), None, true)),
            "configured"
        );
        // ...never on another one; the stream of the answer's own url counts there.
        assert!(
            t.target_for(answer(Some("rtmp://b.example.net/live"), None, false))
                .is_err()
        );
        assert_eq!(
            name(answer(Some("rtmp://b.example.net/live/own"), None, false)),
            "own"
        );
        let other = t
            .target_for(answer(
                Some("rtmp://b.example.net:1936/live"),
                Some("k2"),
                false,
            ))
            .unwrap();
        assert_eq!(
            (other.url.host.as_str(), other.url.port),
            ("b.example.net", 1936)
        );
        assert!(other.guard.is_some());
        // A hook that has no destination fails the attempt with its reason.
        let err = t
            .target_for(OutputResolveOutcome::Unavailable {
                reason: "hook down".into(),
            })
            .unwrap_err();
        assert_eq!(err, "hook down");
        // No opinion: the configured target, no guard.
        let t = t.target_for(OutputResolveOutcome::Configured).unwrap();
        assert!(t.guard.is_none());
    }

    #[test]
    fn a_listener_on_a_rendition_plays_under_the_stream_id() {
        // An output bound to rendition `sd` of the inline stream `tv` runs on the part
        // `tv~sd` (AD-75); validation and the dashboard name it `tv`, so must the server.
        let f = RtmpOutputFactory::new("tv~sd", &listener(&serde_json::json!({}))).unwrap();
        assert_eq!(f.play_name, "tv");
        let f = RtmpOutputFactory::new("news", &listener(&serde_json::json!({}))).unwrap();
        assert_eq!(f.play_name, "news");
        let named = listener(&serde_json::json!({ "name": "hd" }));
        assert_eq!(
            RtmpOutputFactory::new("tv~sd", &named).unwrap().play_name,
            "hd"
        );
    }
}
