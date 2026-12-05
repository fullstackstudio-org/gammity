//! Icecast / SHOUTcast output: the audio of a stream as an internet radio station.
//!
//! The output follows the PAT/PMT of the stream, picks one audio elementary stream (the first
//! one with the configured language that it can carry, else the first one it can carry),
//! reassembles its PES packets and cuts them into whole audio frames: ADTS AAC (`audio/aac`)
//! or MPEG audio layer I-III (`audio/mpeg`). The frames are passed on as they are (no
//! re-encoding). AC-3, E-AC-3, DTS and LATM AAC give the status `unsupported_codec`; a
//! transcoder profile can turn them into AAC.
//!
//! Like HTTP-TS, the output does not listen itself. While it runs it registers an
//! [`IcecastEndpoint`] in the [`IcecastRegistry`] of the [`PlayRegistry`](crate::PlayRegistry)
//! (the path, `/radio/{id}` by default, and the alias `/{stream}/shoutcast`); the play router
//! of `gammity-api` calls [`IcecastEndpoint::open_client`] for every listener after the
//! access gate admitted it.
//!
//! - **Fan-out**: the output task cuts frames and hands them to a shared hub, which keeps the
//!   last two seconds (the burst) and `try_send`s every chunk to the bounded queue of each
//!   listener. The hub never waits for a listener: a full queue drops the chunk, and a
//!   listener that keeps falling behind is closed with `slow_consumer` (the same
//!   [`LagTracker`](crate::http_ts) rule as HTTP-TS). The stream bus is only read by the
//!   output task, so a slow listener cannot hold it up.
//! - **Fast start**: a new listener is first sent the burst, so its player has audio to
//!   decode at once.
//! - **ICY metadata**: a listener that sent `Icy-MetaData: 1` gets `icy-metaint` and, after
//!   every [`METAINT`] audio bytes, a metadata block with `StreamTitle`
//!   ([`IcyInterleaver`]). The title is the programme on air from the EPG (see
//!   [`TitleSource`]), else the stream name; it is refreshed every few seconds and a block
//!   is only filled when the title changed for that listener (otherwise it is the single
//!   zero byte).
//! - **Sessions**: one session per listener (protocol `icecast`) in the session registry, so
//!   listeners show up in the API and can be closed by an administrator.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::IcecastOutput;
use gammity_core::session::{REASON_CLIENT_CLOSED, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED};
use gammity_core::stats::OutputStats;
use gammity_core::{
    NewSession, Output, OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, RecvError,
    Session, SessionError, SessionProtocol, SessionRegistry, StreamId,
};
use gammity_segment::cmaf::audio::{AudioCodec, Parsed, parse_frame};
use gammity_segment::demux::{Pes, PesDemux};
use gammity_segment::psi::PsiTracker;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Codec, Pmt, PmtStream, StreamKind};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::OutputBuildError;
use crate::http_ts::{ClientRequest, LagTracker, PlayRegistryError, SlowPolicy};

/// Default URL path template; `{id}` is the stream id.
pub const DEFAULT_PATH: &str = "/radio/{id}";
/// Audio bytes between two ICY metadata blocks (the Icecast default).
pub const METAINT: usize = 16_000;
/// How much audio a new listener gets at once (the burst), in microseconds.
const BURST_US: u64 = 2_000_000;
/// Chunks that can wait in the queue of one listener.
const QUEUE_CHUNKS: usize = 256;
/// How often the title is asked for again.
const TITLE_REFRESH: Duration = Duration::from_secs(5);
/// Largest audio PES accepted.
const MAX_AUDIO_PES: usize = 1 << 20;
/// Most bytes of an unfinished frame that are kept.
const MAX_CARRY: usize = 1 << 20;
/// Largest metadata block: the length byte counts 16-byte units, at most 255 of them.
const MAX_METADATA: usize = 255 * 16;
/// Close reason of listeners when the audio format of the stream changed (they must
/// reconnect to get the right content type).
pub const REASON_FORMAT_CHANGED: &str = "format_changed";
/// Close reason of listeners when the stream's audio can no longer be carried.
pub const REASON_UNSUPPORTED_CODEC: &str = "unsupported_codec";

/// Where the title of the programme on air comes from (the EPG, wired by the server).
pub trait TitleSource: Send + Sync + std::fmt::Debug {
    /// The title of what is on air on stream `stream` now, if known.
    fn now_playing(&self, stream: &str) -> Option<String>;
}

/// The audio formats the output can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    /// AAC in ADTS (`audio/aac`).
    Aac,
    /// MPEG-1/2 audio layer I-III (`audio/mpeg`).
    Mpeg,
}

impl AudioFormat {
    /// The `Content-Type` of the response.
    #[must_use]
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Aac => "audio/aac",
            Self::Mpeg => "audio/mpeg",
        }
    }

    fn codec(self) -> AudioCodec {
        match self {
            Self::Aac => AudioCodec::Aac,
            Self::Mpeg => AudioCodec::Mpeg,
        }
    }
}

/// The format of a PMT codec, if the output can carry it.
fn format_of(codec: Codec) -> Option<AudioFormat> {
    match codec {
        Codec::AacAdts => Some(AudioFormat::Aac),
        Codec::Mpeg1Audio | Codec::Mpeg2Audio => Some(AudioFormat::Mpeg),
        _ => None,
    }
}

/// The audio track the output serves, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Serve this PID.
    Audio { pid: u16, format: AudioFormat },
    /// Nothing the output can carry.
    Unsupported(String),
}

fn codec_label(codec: Codec) -> String {
    match codec {
        Codec::Ac3 => "AC-3".to_owned(),
        Codec::Eac3 => "E-AC-3".to_owned(),
        Codec::Dts => "DTS".to_owned(),
        Codec::AacLatm => "AAC (LATM)".to_owned(),
        other => format!("{other:?}"),
    }
}

/// Picks the audio track: the first one with `language` that can be carried, else the first
/// one that can be carried.
pub(crate) fn select_audio(pmt: &Pmt, language: Option<&str>) -> Selection {
    let audio: Vec<&PmtStream> = pmt
        .streams
        .iter()
        .filter(|s| s.kind() == StreamKind::Audio)
        .collect();
    let usable: Vec<(&PmtStream, AudioFormat)> = audio
        .iter()
        .filter_map(|s| format_of(s.codec()).map(|f| (*s, f)))
        .collect();
    let by_language = language.and_then(|want| {
        usable.iter().find(|(s, _)| {
            s.language()
                .and_then(|l| l.as_str().map(|l| l.eq_ignore_ascii_case(want)))
                .unwrap_or(false)
        })
    });
    match by_language.or_else(|| usable.first()) {
        Some((s, format)) => Selection::Audio {
            pid: s.pid,
            format: *format,
        },
        None => Selection::Unsupported(match audio.first() {
            Some(s) => format!(
                "{} audio cannot be carried over Icecast (AAC and MPEG audio only; a transcoder \
                 profile can convert it)",
                codec_label(s.codec())
            ),
            None => "the program has no audio track that Icecast can carry (AAC or MPEG audio)"
                .to_owned(),
        }),
    }
}

/// Whole audio frames, ready to be sent.
#[derive(Debug, Clone)]
pub(crate) struct AudioChunk {
    data: Bytes,
    /// Playing time of the frames, in microseconds.
    duration_us: u64,
}

/// What the [`Framer`] cut from a PES payload.
#[derive(Debug, Clone)]
pub(crate) struct Framed {
    chunk: AudioChunk,
    /// Bit rate in bit/s if the frame headers give it (MPEG audio), else 0.
    bitrate: u32,
}

/// Cuts a sequence of PES payloads into whole audio frames; a frame that continues in the
/// next PES waits in `carry`.
#[derive(Debug)]
pub(crate) struct Framer {
    codec: AudioCodec,
    carry: Vec<u8>,
}

impl Framer {
    pub(crate) fn new(format: AudioFormat) -> Self {
        Self {
            codec: format.codec(),
            carry: Vec::new(),
        }
    }

    /// Forgets the unfinished frame (the data before it is gone).
    pub(crate) fn clear(&mut self) {
        self.carry.clear();
    }

    /// Adds the payload of a PES and returns the frames that are complete now. Bytes that
    /// are no frame are skipped (resynchronisation on the next valid header).
    pub(crate) fn push(&mut self, data: &[u8]) -> Option<Framed> {
        self.carry.extend_from_slice(data);
        if self.carry.len() > MAX_CARRY {
            self.carry.clear();
            return None;
        }
        let mut at = 0;
        let mut out = Vec::new();
        let mut duration_us = 0u64;
        let mut bitrate = 0;
        loop {
            match parse_frame(self.codec, &self.carry[at..]) {
                Parsed::Frame(f) => {
                    out.extend_from_slice(&self.carry[at..at + f.len]);
                    at += f.len;
                    duration_us +=
                        u64::from(f.samples) * 1_000_000 / u64::from(f.sample_rate.max(1));
                    // MPEG audio is constant bit rate and says so; for AAC the frame length
                    // only gives the rate of that frame, so the burst is measured instead.
                    if self.codec == AudioCodec::Mpeg {
                        bitrate = f.bitrate;
                    }
                }
                Parsed::Incomplete => break,
                Parsed::Invalid => {
                    at += 1;
                    if at >= self.carry.len() {
                        break;
                    }
                }
            }
        }
        self.carry.drain(..at.min(self.carry.len()));
        (!out.is_empty()).then(|| Framed {
            chunk: AudioChunk {
                data: Bytes::from(out),
                duration_us,
            },
            bitrate,
        })
    }
}

/// The ICY metadata block for `title`: one length byte (in units of 16 bytes) and the text
/// `StreamTitle='...';` padded with zero bytes to that length. Control characters are
/// removed, `'` becomes a typographic apostrophe (the format has no way to escape it) and
/// the title is cut at a character boundary so the block never exceeds 255 units.
#[must_use]
pub fn metadata_block(title: &str) -> Vec<u8> {
    const PREFIX: &str = "StreamTitle='";
    const SUFFIX: &str = "';";
    let budget = MAX_METADATA - PREFIX.len() - SUFFIX.len();
    let mut text = String::with_capacity(title.len().min(budget) + PREFIX.len() + SUFFIX.len());
    text.push_str(PREFIX);
    let mut used = 0;
    for c in title.chars() {
        if c.is_control() {
            continue;
        }
        let c = if c == '\'' { '\u{2019}' } else { c };
        used += c.len_utf8();
        if used > budget {
            break;
        }
        text.push(c);
    }
    text.push_str(SUFFIX);
    let units = text.len().div_ceil(16);
    let mut out = Vec::with_capacity(1 + units * 16);
    // `units` is at most 255: the text is at most `MAX_METADATA` bytes.
    out.push(u8::try_from(units).unwrap_or(u8::MAX));
    out.extend_from_slice(text.as_bytes());
    out.resize(1 + units * 16, 0);
    out
}

/// Inserts ICY metadata blocks into the audio of one listener: after every `metaint` bytes of
/// audio comes a block, the filled one when the title is not the one sent last, else the
/// single zero byte.
#[derive(Debug)]
pub struct IcyInterleaver {
    metaint: usize,
    /// Audio bytes until the next block.
    until: usize,
    last: Arc<str>,
}

impl IcyInterleaver {
    /// An interleaver with a block every `metaint` bytes (at least 1).
    #[must_use]
    pub fn new(metaint: usize) -> Self {
        let metaint = metaint.max(1);
        Self {
            metaint,
            until: metaint,
            last: Arc::from(""),
        }
    }

    /// Appends `audio` to `out`, with a metadata block wherever `metaint` audio bytes have
    /// passed. `title` is what the block says when it differs from the previous one.
    pub fn feed(&mut self, mut audio: &[u8], title: &Arc<str>, out: &mut Vec<u8>) {
        while !audio.is_empty() {
            let n = audio.len().min(self.until);
            out.extend_from_slice(&audio[..n]);
            audio = &audio[n..];
            self.until -= n;
            if self.until == 0 {
                self.until = self.metaint;
                if *self.last == **title {
                    out.push(0);
                } else {
                    out.extend_from_slice(&metadata_block(title));
                    self.last = Arc::clone(title);
                }
            }
        }
    }
}

/// What one listener gets, and what the response says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcecastHead {
    /// `Content-Type`.
    pub content_type: &'static str,
    /// Station name (`icy-name`).
    pub name: String,
    /// Genre (`icy-genre`).
    pub genre: Option<String>,
    /// Bit rate in kbit/s (`icy-br`), when known.
    pub bitrate_kbps: Option<u32>,
    /// `icy-metaint`, when the listener asked for metadata.
    pub metaint: Option<usize>,
}

/// Why a listener cannot be served now.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IcecastError {
    /// The output has not seen the audio of the stream yet.
    #[error("stream not available")]
    NotReady,
    /// The audio cannot be carried.
    #[error("unsupported codec: {0}")]
    Unsupported(String),
    /// `max_clients` is reached.
    #[error("too many clients")]
    Full,
}

struct Listener {
    id: u64,
    tx: mpsc::Sender<Bytes>,
    lag: LagTracker,
    session: Arc<Session>,
    stats: Arc<OutputStats>,
}

#[derive(Default)]
struct HubState {
    format: Option<AudioFormat>,
    unsupported: Option<String>,
    bitrate_kbps: Option<u32>,
    ring: VecDeque<AudioChunk>,
    ring_us: u64,
    ring_bytes: usize,
    listeners: Vec<Listener>,
    next_id: u64,
}

/// The audio of the running output and its listeners; see the module docs.
pub(crate) struct Hub {
    state: Mutex<HubState>,
    title: RwLock<Arc<str>>,
    name: String,
    genre: Option<String>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub").field("name", &self.name).finish()
    }
}

impl Hub {
    fn new(name: String, genre: Option<String>, title: &str) -> Self {
        Self {
            state: Mutex::default(),
            title: RwLock::new(Arc::from(title)),
            name,
            genre,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn title(&self) -> Arc<str> {
        Arc::clone(&self.title.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn set_title(&self, title: &str) {
        let mut t = self.title.write().unwrap_or_else(PoisonError::into_inner);
        if **t != *title {
            *t = Arc::from(title);
        }
    }

    /// Sets what the stream carries; listeners of another format are closed.
    fn set_format(&self, format: Option<AudioFormat>, unsupported: Option<String>) {
        let closing = {
            let mut st = self.lock();
            let reason = if unsupported.is_some() && st.format.is_some() {
                Some(REASON_UNSUPPORTED_CODEC)
            } else if st.format.is_some() && format.is_some() && st.format != format {
                Some(REASON_FORMAT_CHANGED)
            } else {
                None
            };
            if st.format != format {
                st.ring.clear();
                st.ring_us = 0;
                st.ring_bytes = 0;
                st.bitrate_kbps = None;
            }
            st.format = format;
            st.unsupported = unsupported;
            reason.map(|r| (r, std::mem::take(&mut st.listeners)))
        };
        if let Some((reason, listeners)) = closing {
            for l in listeners {
                l.session.close(reason);
            }
        }
    }

    /// Closes every listener.
    fn close_all(&self, reason: &str) {
        let listeners = std::mem::take(&mut self.lock().listeners);
        for l in listeners {
            l.session.close(reason);
        }
    }

    fn remove(&self, id: u64) {
        self.lock().listeners.retain(|l| l.id != id);
    }

    /// Adds `framed` to the burst and queues it for every listener, without waiting.
    fn publish(&self, framed: &Framed) {
        let mut slow: Vec<Arc<Session>> = Vec::new();
        {
            let mut st = self.lock();
            if framed.bitrate > 0 {
                st.bitrate_kbps = Some(framed.bitrate.div_ceil(1000));
            }
            let chunk = &framed.chunk;
            st.ring.push_back(chunk.clone());
            st.ring_us += chunk.duration_us;
            st.ring_bytes += chunk.data.len();
            // Keep about the burst: drop the oldest while the rest still covers it.
            while st.ring.len() > 1
                && st
                    .ring
                    .front()
                    .is_some_and(|f| st.ring_us - f.duration_us >= BURST_US)
            {
                if let Some(old) = st.ring.pop_front() {
                    st.ring_us -= old.duration_us;
                    st.ring_bytes -= old.data.len();
                }
            }
            let now = Instant::now();
            st.listeners
                .retain_mut(|l| match l.tx.try_send(chunk.data.clone()) {
                    Ok(()) => {
                        l.lag.on_delivered();
                        true
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        l.session.dropped_chunks.inc();
                        l.stats.dropped_chunks.inc();
                        if l.lag.on_full(now) {
                            l.session.lag_events.inc();
                            l.stats.lag_events.inc();
                            slow.push(Arc::clone(&l.session));
                            false
                        } else {
                            true
                        }
                    }
                    // The listener left; its watcher closes the session.
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                });
        }
        for session in slow {
            session.close(REASON_SLOW_CONSUMER);
        }
    }
}

fn head_of(st: &HubState, hub: &Hub, meta: bool) -> Result<IcecastHead, IcecastError> {
    if let Some(reason) = &st.unsupported {
        return Err(IcecastError::Unsupported(reason.clone()));
    }
    let Some(format) = st.format else {
        return Err(IcecastError::NotReady);
    };
    // The bit rate from the frame headers, else from the audio in the burst.
    let bitrate_kbps = st.bitrate_kbps.or_else(|| {
        (st.ring_us >= 500_000).then(|| {
            u32::try_from((st.ring_bytes as u64 * 8 * 1000 + st.ring_us / 2) / st.ring_us)
                .unwrap_or(u32::MAX)
        })
    });
    Ok(IcecastHead {
        content_type: format.content_type(),
        name: hub.name.clone(),
        genre: hub.genre.clone(),
        bitrate_kbps,
        metaint: meta.then_some(METAINT),
    })
}

/// A URL path served by one running Icecast output.
#[derive(Debug)]
pub struct IcecastEndpoint {
    path: String,
    alias: Option<String>,
    stream: StreamId,
    output: OutputId,
    max_clients: Option<usize>,
    cancel: CancellationToken,
    stats: Arc<OutputStats>,
    hub: Arc<Hub>,
}

impl IcecastEndpoint {
    /// The URL path (no query).
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The stream this endpoint serves.
    #[must_use]
    pub fn stream(&self) -> &StreamId {
        &self.stream
    }

    /// The output that owns this endpoint.
    #[must_use]
    pub fn output(&self) -> &OutputId {
        &self.output
    }

    /// What the response of a listener looks like now (for a `HEAD` request, and for the
    /// refusal of a listener when the audio cannot be served).
    pub fn describe(&self, meta: bool) -> Result<IcecastHead, IcecastError> {
        head_of(&self.hub.lock(), &self.hub, meta)
    }

    /// Opens a session for a new listener and queues the burst for it. `meta` is whether the
    /// listener sent `Icy-MetaData: 1`.
    ///
    /// Must be called inside a tokio runtime.
    pub fn open_client(
        &self,
        sessions: &SessionRegistry,
        request: ClientRequest,
        meta: bool,
    ) -> Result<IcecastClient, IcecastError> {
        let mut st = self.hub.lock();
        let head = head_of(&st, &self.hub, meta)?;
        let guard = sessions
            .open(
                NewSession {
                    stream: self.stream.clone(),
                    output: self.output.clone(),
                    remote: request.remote,
                    user_agent: request.user_agent,
                    protocol: SessionProtocol::Icecast,
                    peer_info: None,
                    user: request.user,
                    query: request.query,
                    parent_cancel: self.cancel.clone(),
                },
                self.max_clients,
            )
            .map_err(|SessionError::Full(_)| IcecastError::Full)?;
        let session = Arc::clone(guard.session());
        let (tx, queue) = mpsc::channel(QUEUE_CHUNKS);
        // The burst first; it is shorter than the queue, so none of it is lost.
        for chunk in &st.ring {
            if tx.try_send(chunk.data.clone()).is_err() {
                break;
            }
        }
        let id = st.next_id;
        st.next_id += 1;
        st.listeners.push(Listener {
            id,
            tx: tx.clone(),
            lag: LagTracker::new(SlowPolicy::default()),
            session: Arc::clone(&session),
            stats: Arc::clone(&self.stats),
        });
        drop(st);
        // Ends the listener when its session is closed or the client goes away.
        let hub = Arc::clone(&self.hub);
        let watched = Arc::clone(&session);
        tokio::spawn(async move {
            tokio::select! {
                () = watched.cancel_token().cancelled() => {}
                () = tx.closed() => watched.close(REASON_CLIENT_CLOSED),
            }
            hub.remove(id);
            drop(guard);
        });
        Ok(IcecastClient {
            queue,
            session,
            stats: Arc::clone(&self.stats),
            icy: head.metaint.map(IcyInterleaver::new),
            hub: Arc::clone(&self.hub),
            head,
        })
    }
}

/// The audio of one listener, as read by the HTTP response body.
#[derive(Debug)]
pub struct IcecastClient {
    queue: mpsc::Receiver<Bytes>,
    session: Arc<Session>,
    stats: Arc<OutputStats>,
    head: IcecastHead,
    icy: Option<IcyInterleaver>,
    hub: Arc<Hub>,
}

impl IcecastClient {
    /// The listener's session.
    #[must_use]
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// What the response says about the stream.
    #[must_use]
    pub fn head(&self) -> &IcecastHead {
        &self.head
    }

    /// Takes the next piece of the response (audio, with the metadata blocks in it when the
    /// listener asked for them). `Ready(None)` means the session ended; look at
    /// [`IcecastClient::abort_reason`] to see whether the connection should be dropped
    /// abruptly.
    pub fn poll_next_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        if self.session.is_closed() {
            return Poll::Ready(None);
        }
        match self.queue.poll_recv(cx) {
            Poll::Ready(Some(audio)) => {
                let bytes = match &mut self.icy {
                    Some(icy) => {
                        let mut out = Vec::with_capacity(audio.len() + 64);
                        icy.feed(&audio, &self.hub.title(), &mut out);
                        Bytes::from(out)
                    }
                    None => audio,
                };
                self.session.bytes_sent.add(bytes.len() as u64);
                self.session.chunks_sent.inc();
                self.stats.bytes.add(bytes.len() as u64);
                self.stats.chunks.inc();
                Poll::Ready(Some(bytes))
            }
            other => other,
        }
    }

    /// Set when the session ended for a reason the listener should notice as an error (slow
    /// consumer, closed by an administrator, format change); `None` for a normal end.
    #[must_use]
    pub fn abort_reason(&self) -> Option<&str> {
        match self.session.close_reason() {
            Some(REASON_STREAM_STOPPED | REASON_CLIENT_CLOSED) | None => None,
            Some(other) => Some(other),
        }
    }
}

/// The paths served by running Icecast outputs and the source of their titles. Cheap to
/// clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct IcecastRegistry {
    endpoints: Arc<RwLock<HashMap<String, Arc<IcecastEndpoint>>>>,
    titles: Arc<RwLock<Option<Arc<dyn TitleSource>>>>,
}

impl IcecastRegistry {
    /// The endpoint served on `path`, if an output is running for it.
    #[must_use]
    pub fn lookup(&self, path: &str) -> Option<Arc<IcecastEndpoint>> {
        self.endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .cloned()
    }

    /// Paths of all registered endpoints (aliases included), sorted.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        v.sort();
        v
    }

    /// Sets where the titles of the programmes on air come from.
    pub fn set_titles(&self, source: Arc<dyn TitleSource>) {
        *self.titles.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
    }

    fn title_source(&self) -> Option<Arc<dyn TitleSource>> {
        self.titles
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn register(
        &self,
        endpoint: Arc<IcecastEndpoint>,
    ) -> Result<IcecastRegistration, PlayRegistryError> {
        let mut map = self
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = map.get(&endpoint.path)
            && !existing.cancel.is_cancelled()
        {
            return Err(PlayRegistryError::PathInUse(endpoint.path.clone()));
        }
        map.insert(endpoint.path.clone(), Arc::clone(&endpoint));
        // The alias is best effort: another Icecast output of the stream may have it.
        let mut alias = None;
        if let Some(a) = &endpoint.alias
            && map.get(a).is_none_or(|e| e.cancel.is_cancelled())
        {
            map.insert(a.clone(), Arc::clone(&endpoint));
            alias = Some(a.clone());
        }
        Ok(IcecastRegistration {
            registry: self.clone(),
            endpoint,
            alias,
        })
    }
}

/// Keeps an endpoint registered; dropping it unregisters its paths.
#[derive(Debug)]
struct IcecastRegistration {
    registry: IcecastRegistry,
    endpoint: Arc<IcecastEndpoint>,
    alias: Option<String>,
}

impl Drop for IcecastRegistration {
    fn drop(&mut self) {
        let mut map = self
            .registry
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        // Only remove our own entries: a restarted output may already have taken the paths.
        for path in std::iter::once(&self.endpoint.path).chain(self.alias.iter()) {
            if map
                .get(path)
                .is_some_and(|e| Arc::ptr_eq(e, &self.endpoint))
            {
                map.remove(path);
            }
        }
    }
}

/// Creates [`Output`]s for an Icecast output configuration.
#[derive(Debug, Clone)]
pub struct IcecastFactory {
    stream: StreamId,
    output: OutputId,
    path: String,
    alias: String,
    max_clients: Option<usize>,
    name: String,
    genre: Option<String>,
    language: Option<String>,
    /// The title when the EPG knows none: the name of the stream.
    fallback_title: String,
    registry: IcecastRegistry,
}

impl IcecastFactory {
    /// Validates the output configuration of stream `stream_id` (display name
    /// `stream_name`) and builds the factory.
    pub fn new(
        stream_id: &str,
        stream_name: Option<&str>,
        cfg: &IcecastOutput,
        registry: IcecastRegistry,
    ) -> Result<Self, OutputBuildError> {
        let path = cfg
            .path
            .as_deref()
            .unwrap_or(DEFAULT_PATH)
            .replace("{id}", stream_id);
        if !path.starts_with('/') || path.contains(['?', '#']) || path.contains("//") {
            return Err(OutputBuildError::Invalid(format!(
                "invalid HTTP path `{path}`: it must start with `/` and contain no `?`, `#` or `//`"
            )));
        }
        if path == "/" || path.starts_with("/api/") || path == "/api" {
            return Err(OutputBuildError::Invalid(format!(
                "HTTP path `{path}` is reserved"
            )));
        }
        let display = stream_name.unwrap_or(stream_id).to_owned();
        Ok(Self {
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            path,
            alias: format!("/{stream_id}/shoutcast"),
            max_clients: cfg.max_clients.map(|n| n as usize),
            name: cfg.name.clone().unwrap_or_else(|| display.clone()),
            genre: cfg.genre.clone(),
            language: cfg.language.clone(),
            fallback_title: display,
            registry,
        })
    }

    /// The URL path this output serves.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The alias path (`/{stream}/shoutcast`).
    #[must_use]
    pub fn alias(&self) -> &str {
        &self.alias
    }
}

impl OutputFactory for IcecastFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(IcecastTask {
            factory: self.clone(),
        }))
    }
}

#[derive(Debug)]
struct IcecastTask {
    factory: IcecastFactory,
}

/// Follows the PMT of the stream and turns its audio into chunks for the hub.
struct Source {
    psi: PsiTracker,
    demux: PesDemux,
    pmt: Option<Pmt>,
    language: Option<String>,
    plan: Option<(u16, AudioFormat)>,
    framer: Option<Framer>,
    pes: Vec<Pes>,
    hub: Arc<Hub>,
}

impl Source {
    fn new(hub: Arc<Hub>, language: Option<String>) -> Self {
        Self {
            psi: PsiTracker::new(),
            demux: PesDemux::new(),
            pmt: None,
            language,
            plan: None,
            framer: None,
            pes: Vec::new(),
            hub,
        }
    }

    /// Forgets partial data (the bus lagged).
    fn reset(&mut self) {
        self.demux.reset();
        if let Some(f) = &mut self.framer {
            f.clear();
        }
    }

    /// Feeds whole TS packets. Returns a new output status when the PMT changed it.
    fn push(&mut self, data: &[u8]) -> Option<OutputStatus> {
        let mut status = None;
        for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
            let pid = (u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2]);
            if self.psi.is_psi_pid(pid) {
                self.psi.push(raw);
                if self.psi.pmt() != self.pmt.as_ref() {
                    status = Some(self.on_pmt());
                }
                continue;
            }
            if self.plan.is_none() {
                continue;
            }
            self.demux.push(raw, &mut self.pes);
            self.drain();
        }
        status
    }

    fn on_pmt(&mut self) -> OutputStatus {
        self.pmt = self.psi.pmt().cloned();
        let Some(pmt) = &self.pmt else {
            return OutputStatus::Starting;
        };
        match select_audio(pmt, self.language.as_deref()) {
            Selection::Audio { pid, format } => {
                if self.plan != Some((pid, format)) {
                    self.plan = Some((pid, format));
                    self.demux.set_pids(&[(pid, MAX_AUDIO_PES)]);
                    self.demux.reset();
                    self.framer = Some(Framer::new(format));
                }
                self.hub.set_format(Some(format), None);
                OutputStatus::Running
            }
            Selection::Unsupported(reason) => {
                self.plan = None;
                self.framer = None;
                self.demux.set_pids(&[]);
                self.hub.set_format(None, Some(reason.clone()));
                OutputStatus::UnsupportedCodec { reason }
            }
        }
    }

    fn drain(&mut self) {
        if self.pes.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.pes);
        if let Some(framer) = &mut self.framer {
            for pes in &batch {
                if let Some(framed) = framer.push(&pes.data) {
                    self.hub.publish(&framed);
                }
            }
        }
        self.pes = batch;
        self.pes.clear();
    }
}

#[async_trait]
impl Output for IcecastTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let titles = f.registry.title_source();
        let title_now = |titles: &Option<Arc<dyn TitleSource>>| {
            titles
                .as_ref()
                .and_then(|t| t.now_playing(f.stream.as_str()))
                .unwrap_or_else(|| f.fallback_title.clone())
        };
        let hub = Arc::new(Hub::new(
            f.name.clone(),
            f.genre.clone(),
            &title_now(&titles),
        ));
        let endpoint = Arc::new(IcecastEndpoint {
            path: f.path.clone(),
            alias: Some(f.alias.clone()),
            stream: f.stream.clone(),
            output: f.output.clone(),
            max_clients: f.max_clients,
            cancel: ctx.cancel.clone(),
            stats: Arc::clone(&ctx.stats),
            hub: Arc::clone(&hub),
        });
        let _registration = f
            .registry
            .register(endpoint)
            .map_err(|e| OutputError::Other(e.to_string()))?;
        ctx.set_status(OutputStatus::Starting);
        let mut source = Source::new(Arc::clone(&hub), f.language.clone());
        let mut tick = tokio::time::interval(TITLE_REFRESH);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => break,
                _ = tick.tick() => {
                    // The source may have been set after the output started.
                    hub.set_title(&title_now(&f.registry.title_source()));
                }
                received = ctx.bus.recv() => match received {
                    Ok(chunk) => {
                        // A packet capture records the TS the audio is taken from.
                        if ctx.stats.tap.is_active() {
                            ctx.stats.tap.ts(chunk.data());
                        }
                        if let Some(status) = source.push(chunk.data()) {
                            ctx.set_status(status);
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        ctx.stats.lag_events.inc();
                        ctx.stats.dropped_chunks.add(n);
                        source.reset();
                    }
                    Err(RecvError::Closed) => break,
                },
            }
        }
        hub.close_all(REASON_STREAM_STOPPED);
        Ok(())
    }
}

#[cfg(test)]
#[path = "icecast_tests.rs"]
mod tests;
