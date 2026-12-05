//! JPEG preview output (AD-7): one picture per stream, decoded by `ffmpeg` as a short-lived
//! subprocess.
//!
//! The output task subscribes to the stream bus and feeds a [`KeyframeGrabber`], so that the
//! latest keyframe (PAT/PMT, then the video PID from the keyframe on, four pictures long) is
//! always at hand, however long the GOP is. A picture is made by piping that fragment through
//! `ffmpeg -f mpegts -i pipe:0 -frames:v 1 -vf scale=<w>:-2 -q:v <q> -f mjpeg pipe:1`
//! (see [`FfmpegDecoder`]). The decoder sits behind the [`PreviewDecoder`] trait, so an
//! in-process decoder can replace it later and tests can count decodes.
//!
//! Like HTTP-TS and HLS this output does not listen itself: while it runs it registers a
//! [`PreviewEndpoint`] under its path (`/preview/{id}.jpg` by default) in the
//! [`PreviewRegistry`] of the shared `PlayRegistry`; the play router and the API serve the
//! picture from there. There are three modes (`mode`):
//!
//! - `disabled`: the endpoint answers [`PreviewReply::Disabled`]; nothing is buffered and
//!   `ffmpeg` is never started.
//! - `on_demand`: a request makes a picture when the cached one is older than `cache_s`.
//!   Requests that arrive while a picture is being made wait for that same picture
//!   (single flight); a request waits at most [`REQUEST_WAIT`] and then gets the previous
//!   picture (marked stale) or a timeout.
//! - `enabled`: a background timer makes a picture every `interval_s` seconds (start times
//!   are spread over the streams); requests only ever read the cache and never start
//!   `ffmpeg`.
//!
//! A fourth way, `source: "link"`, makes no picture at all: the endpoint asks the
//! [`PreviewRelay`] of the registry (the gammity link, which fetches the picture from the
//! upstream of the stream) when a viewer asks, and never starts `ffmpeg` or buffers the
//! stream. `mode`, `width` and `quality` do not apply to it.
//!
//! All decodes of the process share one limit (`settings.preview_concurrency`, see
//! [`PreviewRuntime`]) and have a timeout of [`DECODE_TIMEOUT`]. Without an `ffmpeg`
//! executable every preview output reports `unavailable` and the rest of the program runs
//! as usual; the detection is repeated when `settings.ffmpeg_path` changes.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arc_swap::{ArcSwap, ArcSwapOption};
use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{PreviewMode, PreviewOutput, PreviewSource};
use gammity_core::stats::OutputStats;
use gammity_core::{
    Output, OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, RecvError, StreamId,
    TsChunk,
};
use gammity_segment::KeyframeGrabber;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Semaphore, broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::OutputBuildError;

/// Default path template; `{id}` is the stream id.
pub const DEFAULT_PATH: &str = "/preview/{id}.jpg";
/// Longest an `ffmpeg` decode may take.
pub const DECODE_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest an `on_demand` request waits for a picture.
pub const REQUEST_WAIT: Duration = Duration::from_secs(6);
/// Most video handed to `ffmpeg` (a keyframe and the pictures after it).
pub const MAX_FRAGMENT_BYTES: usize = 4 * 1024 * 1024;
/// A fragment older than this is not used (the stream stopped; a frozen picture would lie).
const MAX_FRAGMENT_AGE: Duration = Duration::from_secs(30);
/// Largest JPEG accepted from `ffmpeg`.
const MAX_JPEG_BYTES: usize = 8 * 1024 * 1024;
/// How long a generation waits for a complete keyframe in the buffer.
const FRAGMENT_WAIT: Duration = Duration::from_secs(3);
/// Poll interval while waiting for a complete keyframe.
const FRAGMENT_POLL: Duration = Duration::from_millis(100);
/// A failed generation is reported to requests arriving within this time without trying again.
const FAILURE_REUSE: Duration = Duration::from_secs(2);
/// Capacity of the picture event channel.
const EVENT_CAPACITY: usize = 256;
/// Niceness of `ffmpeg` processes (when a `nice` executable exists).
const NICE_LEVEL: &str = "10";

// ---- decoding ---------------------------------------------------------------------------

/// What the picture should look like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewParams {
    /// Width in pixels; the height follows the aspect ratio.
    pub width: u32,
    /// JPEG quality as an ffmpeg `-q:v` value (1 best, 31 worst).
    pub quality: u8,
}

/// Why no picture could be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreviewError {
    /// There is no decoder (no `ffmpeg`).
    #[error("ffmpeg is not available")]
    Unavailable,
    /// The buffer holds no complete keyframe (yet).
    #[error("no complete keyframe in the stream")]
    NoKeyframe,
    /// The decoder could not be started.
    #[error("cannot start ffmpeg: {0}")]
    Spawn(String),
    /// The decoder took longer than [`DECODE_TIMEOUT`].
    #[error("ffmpeg did not finish within {} s", DECODE_TIMEOUT.as_secs())]
    Timeout,
    /// The decoder failed or produced no usable picture.
    #[error("ffmpeg failed: {0}")]
    Failed(String),
    /// The output stopped.
    #[error("the preview output stopped")]
    Stopped,
}

/// Turns a keyframe fragment of an MPEG-TS into one JPEG.
#[async_trait]
pub trait PreviewDecoder: Send + Sync + std::fmt::Debug + 'static {
    /// Decodes the first picture of `fragment` (whole TS packets, starting with PAT and PMT)
    /// and returns it as a JPEG.
    async fn decode(
        &self,
        fragment: &[Bytes],
        params: PreviewParams,
    ) -> Result<Bytes, PreviewError>;
}

/// Decoder that runs `ffmpeg` as a subprocess (no shell, fixed arguments).
#[derive(Debug, Clone)]
pub struct FfmpegDecoder {
    program: PathBuf,
    nice: Option<PathBuf>,
}

impl FfmpegDecoder {
    /// A decoder that runs the `ffmpeg` at `program`. Processes get a lower priority when a
    /// `nice` executable is found in `PATH`.
    #[must_use]
    pub fn new(program: PathBuf) -> Self {
        Self {
            program,
            nice: find_in_path("nice"),
        }
    }

    /// The ffmpeg executable.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    fn command(&self, params: PreviewParams) -> tokio::process::Command {
        let mut cmd = match &self.nice {
            Some(nice) => {
                let mut c = tokio::process::Command::new(nice);
                c.args(["-n", NICE_LEVEL]).arg(&self.program);
                c
            }
            None => tokio::process::Command::new(&self.program),
        };
        cmd.args(["-hide_banner", "-loglevel", "error", "-f", "mpegts", "-i"])
            .arg("pipe:0")
            .args(["-frames:v", "1", "-vf"])
            .arg(format!("scale={}:-2", params.width))
            .args(["-q:v"])
            .arg(params.quality.to_string())
            .args(["-f", "mjpeg", "pipe:1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }
}

#[async_trait]
impl PreviewDecoder for FfmpegDecoder {
    async fn decode(
        &self,
        fragment: &[Bytes],
        params: PreviewParams,
    ) -> Result<Bytes, PreviewError> {
        let mut child = self
            .command(params)
            .spawn()
            .map_err(|e| PreviewError::Spawn(e.to_string()))?;
        let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(PreviewError::Spawn("no pipes".into()));
        };
        let parts: Vec<Bytes> = fragment.to_vec();
        let feed = async move {
            for part in parts {
                // ffmpeg stops reading after the first picture: a broken pipe is fine.
                if stdin.write_all(&part).await.is_err() {
                    break;
                }
            }
            drop(stdin);
        };
        let read_out = async {
            let mut out = Vec::new();
            let _ = (&mut stdout)
                .take(MAX_JPEG_BYTES as u64 + 1)
                .read_to_end(&mut out)
                .await;
            out
        };
        let read_err = async {
            let mut err = Vec::new();
            let _ = (&mut stderr).take(4096).read_to_end(&mut err).await;
            err
        };
        let run = async {
            let ((), out, err) = tokio::join!(feed, read_out, read_err);
            let status = child.wait().await;
            (out, err, status)
        };
        let Ok((out, err, status)) = tokio::time::timeout(DECODE_TIMEOUT, run).await else {
            // `kill_on_drop` ends the process when `child` goes out of scope below; kill and
            // reap it now so no zombie waits for the runtime.
            let _ = child.kill().await;
            return Err(PreviewError::Timeout);
        };
        let status = status.map_err(|e| PreviewError::Failed(e.to_string()))?;
        if !status.success() || !is_jpeg(&out) {
            let text = String::from_utf8_lossy(&err);
            let text = text.trim();
            return Err(PreviewError::Failed(if text.is_empty() {
                format!("exit status {status}, {} bytes of output", out.len())
            } else {
                text.lines().last().unwrap_or(text).to_owned()
            }));
        }
        Ok(Bytes::from(out))
    }
}

/// Whether `data` looks like a complete JPEG (start and end markers).
#[must_use]
pub fn is_jpeg(data: &[u8]) -> bool {
    data.len() > 4
        && data.len() <= MAX_JPEG_BYTES
        && data.starts_with(&[0xFF, 0xD8])
        && data.ends_with(&[0xFF, 0xD9])
}

/// Width and height of a JPEG, read from its first start-of-frame marker. `None` when `data`
/// is not a JPEG or has no frame header.
#[must_use]
pub fn jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return None;
        }
        let marker = data[i + 1];
        // Fill bytes and markers without a length.
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            i += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([data[i + 2], data[i + 3]]));
        // SOF0..SOF15 except DHT (C4), JPG (C8) and DAC (CC).
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let f = data.get(i + 4..i + 9)?;
            let height = u32::from(u16::from_be_bytes([f[1], f[2]]));
            let width = u32::from(u16::from_be_bytes([f[3], f[4]]));
            return Some((width, height));
        }
        i += 2 + len;
    }
    None
}

// ---- executables ------------------------------------------------------------------------

// One detection for the preview decoder and the transcoder probe (see `gammity_core::ffmpeg`).
pub use gammity_core::ffmpeg::{detect_ffmpeg, find_in_path};

// ---- runtime ----------------------------------------------------------------------------

struct RtState {
    decoder: Option<Arc<dyn PreviewDecoder>>,
    ffmpeg: Option<PathBuf>,
    limit: Arc<Semaphore>,
    concurrency: u32,
    /// The `ffmpeg_path` setting this state was detected for (`None`: never configured).
    configured: Option<Option<String>>,
}

impl std::fmt::Debug for RtState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtState")
            .field("ffmpeg", &self.ffmpeg)
            .field("concurrency", &self.concurrency)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct RtInner {
    state: ArcSwap<RtState>,
    /// Whether a decoder exists; outputs follow it.
    available: watch::Sender<bool>,
    /// Test decoders are never replaced by [`PreviewRuntime::configure`].
    fixed: AtomicBool,
}

/// The process-wide decoder and its concurrency limit (`settings.ffmpeg_path` and
/// `settings.preview_concurrency`). Cheap to clone; clones share state. Both settings can
/// change while gammity runs ([`PreviewRuntime::configure`]).
#[derive(Debug, Clone)]
pub struct PreviewRuntime {
    inner: Arc<RtInner>,
}

impl Default for PreviewRuntime {
    /// `ffmpeg` from `PATH`, two concurrent decodes.
    fn default() -> Self {
        let rt = Self::empty();
        rt.configure(
            None,
            gammity_config::model::Settings::default().preview_concurrency,
        );
        rt
    }
}

impl PreviewRuntime {
    fn empty() -> Self {
        let state = RtState {
            decoder: None,
            ffmpeg: None,
            limit: Arc::new(Semaphore::new(1)),
            concurrency: 1,
            configured: None,
        };
        Self {
            inner: Arc::new(RtInner {
                state: ArcSwap::from_pointee(state),
                available: watch::channel(false).0,
                fixed: AtomicBool::new(false),
            }),
        }
    }

    /// A runtime with a fixed decoder (tests and in-process decoders).
    #[must_use]
    pub fn with_decoder(decoder: Arc<dyn PreviewDecoder>, concurrency: u32) -> Self {
        let rt = Self::empty();
        rt.inner.fixed.store(true, Ordering::Relaxed);
        let concurrency = concurrency.max(1);
        rt.inner.state.store(Arc::new(RtState {
            decoder: Some(decoder),
            ffmpeg: None,
            limit: Arc::new(Semaphore::new(concurrency as usize)),
            concurrency,
            configured: None,
        }));
        rt.inner.available.send_replace(true);
        rt
    }

    /// Applies `settings.ffmpeg_path` and `settings.preview_concurrency`: detects `ffmpeg`
    /// again when the path changed and resizes the limit when the concurrency changed.
    /// Decodes that are running keep the limit they started under.
    pub fn configure(&self, ffmpeg_path: Option<&str>, concurrency: u32) {
        if self.inner.fixed.load(Ordering::Relaxed) {
            return;
        }
        let concurrency = concurrency.max(1);
        let current = self.inner.state.load();
        let want = Some(ffmpeg_path.map(str::to_owned));
        let same_path = current.configured == want;
        if same_path && current.concurrency == concurrency {
            return;
        }
        let (decoder, ffmpeg) = if same_path {
            (current.decoder.clone(), current.ffmpeg.clone())
        } else {
            match detect_ffmpeg(ffmpeg_path) {
                Some(p) => (
                    Some(Arc::new(FfmpegDecoder::new(p.clone())) as Arc<dyn PreviewDecoder>),
                    Some(p),
                ),
                None => (None, None),
            }
        };
        let limit = if current.concurrency == concurrency {
            Arc::clone(&current.limit)
        } else {
            Arc::new(Semaphore::new(concurrency as usize))
        };
        let available = decoder.is_some();
        self.inner.state.store(Arc::new(RtState {
            decoder,
            ffmpeg,
            limit,
            concurrency,
            configured: want,
        }));
        self.inner.available.send_replace(available);
    }

    /// Looks for `ffmpeg` again while there is no decoder (it may have been installed after
    /// gammity started), with the `ffmpeg_path` of the last [`PreviewRuntime::configure`].
    /// Returns whether previews can be made afterwards. A runtime that has a decoder is left
    /// alone: a changed setting goes through `configure`.
    pub fn redetect(&self) -> bool {
        if self.inner.fixed.load(Ordering::Relaxed) {
            return true;
        }
        let current = self.inner.state.load();
        if current.decoder.is_some() {
            return true;
        }
        let configured = current.configured.clone().flatten();
        let Some(path) = detect_ffmpeg(configured.as_deref()) else {
            return false;
        };
        tracing::info!(ffmpeg = %path.display(), "ffmpeg found: previews are available now");
        self.inner.state.store(Arc::new(RtState {
            decoder: Some(Arc::new(FfmpegDecoder::new(path.clone())) as Arc<dyn PreviewDecoder>),
            ffmpeg: Some(path),
            limit: Arc::clone(&current.limit),
            concurrency: current.concurrency,
            configured: current.configured.clone(),
        }));
        self.inner.available.send_replace(true);
        true
    }

    /// Calls [`PreviewRuntime::redetect`] every `every` while no decoder exists, until
    /// `cancel` fires.
    pub async fn redetect_while_missing(&self, every: Duration, cancel: CancellationToken) {
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(every) => {}
            }
            self.redetect();
        }
    }

    /// Whether previews can be made.
    #[must_use]
    pub fn available(&self) -> bool {
        self.inner.state.load().decoder.is_some()
    }

    /// The `ffmpeg` executable in use, when one was found.
    #[must_use]
    pub fn ffmpeg_path(&self) -> Option<PathBuf> {
        self.inner.state.load().ffmpeg.clone()
    }

    /// The current limit on concurrent decodes.
    #[must_use]
    pub fn concurrency(&self) -> u32 {
        self.inner.state.load().concurrency
    }

    /// Follows [`PreviewRuntime::available`].
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<bool> {
        self.inner.available.subscribe()
    }

    /// Decodes `fragment` once a slot of the concurrency limit is free.
    pub async fn decode(
        &self,
        fragment: &[Bytes],
        params: PreviewParams,
    ) -> Result<Bytes, PreviewError> {
        let (decoder, limit) = {
            let state = self.inner.state.load();
            (state.decoder.clone(), Arc::clone(&state.limit))
        };
        let decoder = decoder.ok_or(PreviewError::Unavailable)?;
        let _slot = limit
            .acquire_owned()
            .await
            .map_err(|_| PreviewError::Unavailable)?;
        decoder.decode(fragment, params).await
    }
}

// ---- pictures ---------------------------------------------------------------------------

/// One generated picture.
#[derive(Debug, Clone)]
pub struct PreviewImage {
    /// The JPEG.
    pub bytes: Bytes,
    /// Entity tag (quoted), a hash of the bytes.
    pub etag: String,
    /// When it was made, Unix milliseconds.
    pub time_ms: u64,
    taken: Instant,
}

impl PreviewImage {
    /// A picture made from `jpeg` now (the caller has checked that it is a JPEG).
    #[must_use]
    pub fn from_jpeg(jpeg: Bytes) -> Self {
        Self::new(jpeg)
    }

    fn new(bytes: Bytes) -> Self {
        let mut h = DefaultHasher::new();
        bytes.hash(&mut h);
        Self {
            etag: format!("\"{:016x}\"", h.finish()),
            bytes,
            time_ms: now_ms(),
            taken: Instant::now(),
        }
    }

    /// Time since the picture was made.
    #[must_use]
    pub fn age(&self) -> Duration {
        self.taken.elapsed()
    }

    /// Whether an `If-None-Match` header value names this picture (`*`, a list, weak tags).
    #[must_use]
    pub fn matches(&self, if_none_match: &str) -> bool {
        let ours = self.etag.trim_matches('"');
        if_none_match
            .split(',')
            .map(str::trim)
            .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t).trim_matches('"') == ours)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A new picture was made (`stream.preview` on the WebSocket).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewEvent {
    /// Stream the picture belongs to.
    pub stream: StreamId,
    /// Preview output that made it.
    pub output: OutputId,
    /// Entity tag of the new picture.
    pub etag: String,
    /// When it was made, Unix milliseconds.
    pub time_ms: u64,
}

/// What a request for a picture gets.
#[derive(Debug, Clone)]
pub enum PreviewReply {
    /// The picture; `stale` when it is older than the cache lifetime and a fresh one could
    /// not be made in time (`X-Preview-Stale`).
    Image {
        /// The picture.
        image: Arc<PreviewImage>,
        /// See above.
        stale: bool,
    },
    /// Mode `disabled`.
    Disabled,
    /// No `ffmpeg`.
    Unavailable,
    /// Mode `enabled`: the first picture is not made yet.
    Pending,
    /// Mode `on_demand`: no picture within [`REQUEST_WAIT`].
    Timeout,
    /// Making the picture failed.
    Failed(String),
    /// `source: "link"`: the picture cannot be had from the upstream (and no recent one is
    /// kept); the text says why.
    Unreachable(String),
}

/// What the [`PreviewRelay`] answers for a stream.
#[derive(Debug, Clone)]
pub enum RelayAnswer {
    /// The picture of the upstream; `stale` when it is older than the cache time because the
    /// upstream could not be reached.
    Image {
        /// The picture.
        image: Arc<PreviewImage>,
        /// See above.
        stale: bool,
    },
    /// The upstream has no preview for the stream (any more).
    Disabled,
    /// The picture cannot be had; the text says why.
    Unavailable(String),
}

/// Fetches the picture of a stream from outside: the gammity link implements it, for preview
/// outputs with `source: "link"`.
#[async_trait]
pub trait PreviewRelay: Send + Sync + std::fmt::Debug + 'static {
    /// The picture of `stream` (its upstream's): from the relay's cache while it is current,
    /// else fetched. Called when a viewer asks, never on a timer.
    async fn fetch(&self, stream: &StreamId) -> RelayAnswer;
}

/// How a preview output is doing, for the dashboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewState {
    /// Mode `disabled`.
    Disabled,
    /// No `ffmpeg`.
    Unavailable,
    /// No picture yet.
    Waiting,
    /// A picture exists.
    Ready,
    /// The last attempt failed and there is no picture.
    Error(String),
}

#[derive(Debug, Clone)]
enum Flight {
    Running,
    Done(Instant, Result<Arc<PreviewImage>, PreviewError>),
}

// ---- endpoint ---------------------------------------------------------------------------

/// The resources of one running preview output.
#[derive(Debug)]
pub struct PreviewEndpoint {
    path: String,
    stream: StreamId,
    output: OutputId,
    mode: PreviewMode,
    params: PreviewParams,
    cache: Duration,
    cancel: CancellationToken,
    runtime: PreviewRuntime,
    events: broadcast::Sender<PreviewEvent>,
    grabber: Mutex<KeyframeGrabber>,
    image: ArcSwapOption<PreviewImage>,
    flight: Mutex<Option<watch::Receiver<Flight>>>,
    last_error: Mutex<Option<String>>,
    /// `source: "link"`: the picture comes from the relay (the rest of the decoding state
    /// stays unused).
    link: bool,
    relay: RelaySlot,
    /// `source: "link"`: the upstream said it has no preview.
    disabled: AtomicBool,
}

/// Where the relay of the registry is kept (set once the gammity link runs).
type RelaySlot = Arc<RwLock<Option<Arc<dyn PreviewRelay>>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PreviewEndpoint {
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

    /// The configured mode.
    #[must_use]
    pub fn mode(&self) -> PreviewMode {
        self.mode
    }

    /// Bytes of stream data held for the next picture (always 0 in mode `disabled`).
    #[must_use]
    pub fn buffered_bytes(&self) -> usize {
        lock(&self.grabber).buffered_bytes()
    }

    /// The latest picture, whatever its age.
    #[must_use]
    pub fn latest(&self) -> Option<Arc<PreviewImage>> {
        self.image.load_full()
    }

    /// How this output is doing.
    #[must_use]
    pub fn state(&self) -> PreviewState {
        if self.link {
            if self.disabled.load(Ordering::Relaxed) {
                return PreviewState::Disabled;
            }
            if self.image.load().is_some() {
                return PreviewState::Ready;
            }
            return match lock(&self.last_error).clone() {
                Some(e) => PreviewState::Error(e),
                None => PreviewState::Waiting,
            };
        }
        if self.mode == PreviewMode::Disabled {
            return PreviewState::Disabled;
        }
        if !self.runtime.available() {
            return PreviewState::Unavailable;
        }
        if self.image.load().is_some() {
            return PreviewState::Ready;
        }
        match lock(&self.last_error).clone() {
            Some(e) => PreviewState::Error(e),
            None => PreviewState::Waiting,
        }
    }

    /// Answers a request for the picture according to the mode (see the module docs).
    pub async fn fetch(self: &Arc<Self>) -> PreviewReply {
        if self.link {
            return self.fetch_link().await;
        }
        match self.mode {
            PreviewMode::Disabled => PreviewReply::Disabled,
            _ if !self.runtime.available() => PreviewReply::Unavailable,
            PreviewMode::Enabled => match self.image.load_full() {
                Some(image) => PreviewReply::Image {
                    image,
                    stale: false,
                },
                None => PreviewReply::Pending,
            },
            PreviewMode::OnDemand => self.fetch_on_demand().await,
        }
    }

    /// `source: "link"`: the relay's picture; a new one is announced like a decoded one.
    async fn fetch_link(&self) -> PreviewReply {
        let relay = self
            .relay
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(relay) = relay else {
            return PreviewReply::Unreachable("the gammity link is not running".to_owned());
        };
        match relay.fetch(&self.stream).await {
            RelayAnswer::Image { image, stale } => {
                self.disabled.store(false, Ordering::Relaxed);
                *lock(&self.last_error) = None;
                let known = self
                    .image
                    .load()
                    .as_ref()
                    .is_some_and(|current| current.etag == image.etag);
                if !known {
                    self.image.store(Some(Arc::clone(&image)));
                    // No receivers is the normal case without open dashboards.
                    let _ = self.events.send(PreviewEvent {
                        stream: self.stream.clone(),
                        output: self.output.clone(),
                        etag: image.etag.clone(),
                        time_ms: image.time_ms,
                    });
                }
                PreviewReply::Image { image, stale }
            }
            RelayAnswer::Disabled => {
                self.disabled.store(true, Ordering::Relaxed);
                self.image.store(None);
                PreviewReply::Disabled
            }
            RelayAnswer::Unavailable(why) => {
                self.disabled.store(false, Ordering::Relaxed);
                *lock(&self.last_error) = Some(why.clone());
                PreviewReply::Unreachable(why)
            }
        }
    }

    async fn fetch_on_demand(self: &Arc<Self>) -> PreviewReply {
        if let Some(image) = self.fresh() {
            return PreviewReply::Image {
                image,
                stale: false,
            };
        }
        let mut flight = self.start_or_join(true);
        let wait = async {
            loop {
                let done = match &*flight.borrow() {
                    Flight::Done(_, result) => Some(result.clone()),
                    Flight::Running => None,
                };
                if let Some(result) = done {
                    return result;
                }
                if flight.changed().await.is_err() {
                    return Err(PreviewError::Stopped);
                }
            }
        };
        let stale = |fallback: PreviewReply| match self.image.load_full() {
            Some(image) => PreviewReply::Image { image, stale: true },
            None => fallback,
        };
        match tokio::time::timeout(REQUEST_WAIT, wait).await {
            Ok(Ok(image)) => PreviewReply::Image {
                image,
                stale: false,
            },
            Ok(Err(PreviewError::Unavailable)) => PreviewReply::Unavailable,
            Ok(Err(e)) => stale(PreviewReply::Failed(e.to_string())),
            Err(_) => stale(PreviewReply::Timeout),
        }
    }

    /// The cached picture while it is younger than `cache_s`.
    fn fresh(&self) -> Option<Arc<PreviewImage>> {
        self.image.load_full().filter(|i| i.age() < self.cache)
    }

    /// Joins the generation in progress, or starts one. For requests (`reuse_done`) a
    /// generation that finished a moment ago (with a picture that is still fresh, or with a
    /// failure) is joined as well, so a burst of requests never starts a second `ffmpeg`.
    fn start_or_join(self: &Arc<Self>, reuse_done: bool) -> watch::Receiver<Flight> {
        let mut slot = lock(&self.flight);
        if let Some(rx) = slot.as_ref() {
            let reuse = match &*rx.borrow() {
                Flight::Running => true,
                Flight::Done(at, Ok(image)) => {
                    reuse_done && image.age() < self.cache && at.elapsed() < self.cache
                }
                Flight::Done(at, Err(_)) => reuse_done && at.elapsed() < FAILURE_REUSE,
            };
            if reuse {
                return rx.clone();
            }
        }
        let (tx, rx) = watch::channel(Flight::Running);
        *slot = Some(rx.clone());
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let result = tokio::select! {
                () = this.cancel.cancelled() => Err(PreviewError::Stopped),
                r = this.generate() => r,
            };
            match &result {
                Ok(_) => *lock(&this.last_error) = None,
                Err(e) => {
                    tracing::debug!(stream = %this.stream, output = %this.output, "preview failed: {e}");
                    *lock(&this.last_error) = Some(e.to_string());
                }
            }
            tx.send_replace(Flight::Done(Instant::now(), result));
        });
        rx
    }

    /// Starts a generation in the background unless one is in progress (the timer of mode
    /// `enabled`).
    fn kick(self: &Arc<Self>) {
        drop(self.start_or_join(false));
    }

    /// Makes a picture from the buffer and publishes it.
    async fn generate(self: &Arc<Self>) -> Result<Arc<PreviewImage>, PreviewError> {
        let deadline = Instant::now() + FRAGMENT_WAIT;
        let fragment = loop {
            if let Some(fragment) = self.fragment() {
                break fragment;
            }
            if Instant::now() >= deadline {
                return Err(PreviewError::NoKeyframe);
            }
            tokio::time::sleep(FRAGMENT_POLL).await;
        };
        let jpeg = self.runtime.decode(&fragment, self.params).await?;
        let image = Arc::new(PreviewImage::new(jpeg));
        self.image.store(Some(Arc::clone(&image)));
        // No receivers is the normal case without open dashboards.
        let _ = self.events.send(PreviewEvent {
            stream: self.stream.clone(),
            output: self.output.clone(),
            etag: image.etag.clone(),
            time_ms: image.time_ms,
        });
        Ok(image)
    }

    /// The latest complete keyframe fragment of the stream.
    fn fragment(&self) -> Option<Vec<Bytes>> {
        lock(&self.grabber).fragment(MAX_FRAGMENT_AGE)
    }

    fn feed(&self, chunk: &TsChunk) {
        lock(&self.grabber).push(chunk.data());
    }

    fn discontinuity(&self) {
        lock(&self.grabber).discontinuity();
    }

    fn clear_buffer(&self) {
        *lock(&self.grabber) = KeyframeGrabber::new(MAX_FRAGMENT_BYTES);
    }
}

// ---- registry ---------------------------------------------------------------------------

/// Error when registering a path.
pub use crate::PlayRegistryError as PreviewRegistryError;

#[derive(Debug)]
struct RegInner {
    endpoints: RwLock<HashMap<String, Arc<PreviewEndpoint>>>,
    events: broadcast::Sender<PreviewEvent>,
    runtime: PreviewRuntime,
    relay: RelaySlot,
}

/// The paths of the running preview outputs, the picture events and the decoder runtime.
/// Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct PreviewRegistry {
    inner: Arc<RegInner>,
}

impl Default for PreviewRegistry {
    fn default() -> Self {
        Self::with_runtime(PreviewRuntime::default())
    }
}

impl PreviewRegistry {
    /// A registry whose outputs decode with `runtime`.
    #[must_use]
    pub fn with_runtime(runtime: PreviewRuntime) -> Self {
        Self {
            inner: Arc::new(RegInner {
                endpoints: RwLock::default(),
                events: broadcast::channel(EVENT_CAPACITY).0,
                runtime,
                relay: RelaySlot::default(),
            }),
        }
    }

    /// Sets what outputs with `source: "link"` fetch their pictures from (the gammity link).
    pub fn set_relay(&self, relay: Arc<dyn PreviewRelay>) {
        *self
            .inner
            .relay
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(relay);
    }

    /// The decoder and its limit.
    #[must_use]
    pub fn runtime(&self) -> &PreviewRuntime {
        &self.inner.runtime
    }

    /// New pictures of all preview outputs.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<PreviewEvent> {
        self.inner.events.subscribe()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, Arc<PreviewEndpoint>>> {
        self.inner
            .endpoints
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The endpoint served on `path`.
    #[must_use]
    pub fn lookup(&self, path: &str) -> Option<Arc<PreviewEndpoint>> {
        self.read().get(path).cloned()
    }

    /// The preview endpoint of `stream` (the one with the lowest output id when there are
    /// several).
    #[must_use]
    pub fn for_stream(&self, stream: &StreamId) -> Option<Arc<PreviewEndpoint>> {
        self.read()
            .values()
            .filter(|e| &e.stream == stream)
            .min_by(|a, b| a.output.cmp(&b.output))
            .cloned()
    }

    /// The endpoint of one output of `stream`.
    #[must_use]
    pub fn endpoint(&self, stream: &StreamId, output: &OutputId) -> Option<Arc<PreviewEndpoint>> {
        self.read()
            .values()
            .find(|e| &e.stream == stream && &e.output == output)
            .cloned()
    }

    /// Paths of all registered endpoints, sorted.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self.read().keys().cloned().collect();
        v.sort();
        v
    }

    fn register(
        &self,
        endpoint: Arc<PreviewEndpoint>,
    ) -> Result<PreviewRegistration, PreviewRegistryError> {
        let mut map = self
            .inner
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = map.get(&endpoint.path)
            && !existing.cancel.is_cancelled()
        {
            return Err(PreviewRegistryError::PathInUse(endpoint.path.clone()));
        }
        map.insert(endpoint.path.clone(), Arc::clone(&endpoint));
        Ok(PreviewRegistration {
            registry: self.clone(),
            endpoint,
        })
    }
}

/// Keeps an endpoint registered; dropping it unregisters the path.
#[derive(Debug)]
struct PreviewRegistration {
    registry: PreviewRegistry,
    endpoint: Arc<PreviewEndpoint>,
}

impl Drop for PreviewRegistration {
    fn drop(&mut self) {
        let mut map = self
            .registry
            .inner
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(&self.endpoint.path)
            .is_some_and(|e| Arc::ptr_eq(e, &self.endpoint))
        {
            map.remove(&self.endpoint.path);
        }
    }
}

// ---- factory and task -------------------------------------------------------------------

/// Creates [`Output`]s for a preview output configuration.
#[derive(Debug, Clone)]
pub struct PreviewFactory {
    stream: StreamId,
    output: OutputId,
    path: String,
    source: PreviewSource,
    mode: PreviewMode,
    interval: Duration,
    cache: Duration,
    params: PreviewParams,
    registry: PreviewRegistry,
}

impl PreviewFactory {
    /// Validates the output configuration of stream `stream_id` and builds the factory.
    pub fn new(
        stream_id: &str,
        cfg: &PreviewOutput,
        registry: PreviewRegistry,
    ) -> Result<Self, OutputBuildError> {
        let path = cfg
            .path
            .as_deref()
            .unwrap_or(DEFAULT_PATH)
            .replace("{id}", stream_id);
        if !path.starts_with('/') || path.contains(['?', '#']) || path.contains("//") {
            return Err(OutputBuildError::Invalid(format!(
                "invalid preview path `{path}`: it must start with `/` and contain no `?`, `#` or `//`"
            )));
        }
        if path == "/" || path == "/api" || path.starts_with("/api/") {
            return Err(OutputBuildError::Invalid(format!(
                "preview path `{path}` is reserved"
            )));
        }
        if cfg.interval_s == 0 {
            return Err(OutputBuildError::Invalid(
                "interval_s must be at least 1".into(),
            ));
        }
        Ok(Self {
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            path,
            source: cfg.source,
            // A relayed picture is fetched when a viewer asks, like `on_demand`.
            mode: match cfg.source {
                PreviewSource::Decode => cfg.mode,
                PreviewSource::Link => PreviewMode::OnDemand,
            },
            interval: Duration::from_secs(u64::from(cfg.interval_s)),
            cache: Duration::from_secs(u64::from(cfg.cache_s)),
            params: PreviewParams {
                width: cfg.width,
                quality: cfg.quality,
            },
            registry,
        })
    }

    /// The URL path of the picture.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// When the first picture of `mode: enabled` is made: spread over the interval (up to
    /// 10 s) from a hash of the stream and output, so many streams do not decode together.
    fn first_delay(&self) -> Duration {
        let mut h = DefaultHasher::new();
        self.stream.as_str().hash(&mut h);
        self.output.as_str().hash(&mut h);
        let spread = u64::try_from(self.interval.as_millis().min(10_000)).unwrap_or(10_000);
        Duration::from_millis(500 + h.finish() % spread.max(1))
    }
}

impl OutputFactory for PreviewFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(PreviewTask {
            factory: self.clone(),
        }))
    }
}

#[derive(Debug)]
struct PreviewTask {
    factory: PreviewFactory,
}

fn unavailable_status() -> OutputStatus {
    OutputStatus::Unavailable {
        reason: "ffmpeg was not found; install it or set settings.ffmpeg_path".to_owned(),
    }
}

fn set_status(status: &watch::Sender<OutputStatus>, new: OutputStatus) {
    status.send_if_modified(|s| {
        if *s == new {
            false
        } else {
            *s = new;
            true
        }
    });
}

#[async_trait]
impl Output for PreviewTask {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let OutputCtx {
            mut bus,
            status,
            cancel,
            stats,
            ..
        } = ctx;
        let runtime = f.registry.runtime().clone();
        let endpoint = Arc::new(PreviewEndpoint {
            path: f.path.clone(),
            stream: f.stream.clone(),
            output: f.output.clone(),
            mode: f.mode,
            params: f.params,
            cache: f.cache,
            cancel: cancel.clone(),
            runtime: runtime.clone(),
            events: f.registry.inner.events.clone(),
            grabber: Mutex::new(KeyframeGrabber::new(MAX_FRAGMENT_BYTES)),
            image: ArcSwapOption::empty(),
            flight: Mutex::new(None),
            last_error: Mutex::new(None),
            link: f.source == PreviewSource::Link,
            relay: Arc::clone(&f.registry.inner.relay),
            disabled: AtomicBool::new(false),
        });
        let _registration = f
            .registry
            .register(Arc::clone(&endpoint))
            .map_err(|e| OutputError::Other(e.to_string()))?;

        if f.source == PreviewSource::Link {
            // The picture is the upstream's: nothing is buffered, no `ffmpeg` runs and the
            // output does not depend on it being installed.
            drop(bus);
            status.send_replace(OutputStatus::Running);
            cancel.cancelled().await;
            return Ok(());
        }

        if f.mode == PreviewMode::Disabled {
            // Nothing is buffered and nothing is decoded; the endpoint only answers 404.
            drop(bus);
            status.send_replace(OutputStatus::Running);
            cancel.cancelled().await;
            return Ok(());
        }

        let mut availability = runtime.watch();
        let mut available = runtime.available();
        set_status(
            &status,
            if available {
                OutputStatus::Running
            } else {
                unavailable_status()
            },
        );
        let mut ticker = (f.mode == PreviewMode::Enabled).then(|| {
            let mut t =
                tokio::time::interval_at(tokio::time::Instant::now() + f.first_delay(), f.interval);
            t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            t
        });
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                changed = availability.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    available = *availability.borrow_and_update();
                    if available {
                        set_status(&status, OutputStatus::Running);
                    } else {
                        endpoint.clear_buffer();
                        set_status(&status, unavailable_status());
                    }
                }
                () = async {
                    match ticker.as_mut() {
                        Some(t) => { t.tick().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if available {
                        endpoint.kick();
                    }
                }
                received = bus.recv() => match received {
                    Ok(chunk) => {
                        if available {
                            // A packet capture records the TS the pictures are taken from.
                            if stats.tap.is_active() {
                                stats.tap.ts(chunk.data());
                            }
                            endpoint.feed(&chunk);
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        record_lag(&stats, n);
                        if available {
                            endpoint.discontinuity();
                        }
                    }
                    Err(RecvError::Closed) => break,
                },
            }
        }
        Ok(())
    }
}

fn record_lag(stats: &OutputStats, n: u64) {
    stats.lag_events.inc();
    stats.dropped_chunks.add(n);
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
