//! Image input: a still picture (PNG or JPEG) as a low-bitrate transport stream, typically the
//! last backup input of a stream ("no signal" slate).
//!
//! # Rendering once, looping forever
//!
//! When the source starts for the first time, `ffmpeg` renders [`LOOP_SECONDS`] of TS into
//! memory (no shell, a fixed argument list):
//!
//! ```text
//! ffmpeg -nostdin -loop 1 -framerate <fps> -i <picture> [-f lavfi -i anullsrc=r=48000:cl=stereo]
//!        -t 3 -vf scale+pad[,drawtext] -c:v libx264 -tune stillimage -g <fps> -b:v <kbps>k
//!        [-c:a mp2|aac -b:a 64k] -f mpegts pipe:1
//! ```
//!
//! The rendered loop is kept by the factory, so a restart of the source (or of the stream)
//! does not run `ffmpeg` again; a changed input in the config builds a new factory and renders
//! anew. A picture given as `url` is fetched over HTTP(S) first (at most [`MAX_PICTURE_BYTES`])
//! and handed to `ffmpeg` as a temporary file; both kinds are checked to be PNG or JPEG.
//!
//! The loop is then played on a **continuous timeline**: in pass `k` every PCR is moved by
//! `k * P` and every PES PTS/DTS by `k * P` (90 kHz), where `P` is the loop period (the span of
//! all timestamps in the loop plus one frame). Continuity counters are continued across the
//! wrap with the [`LoopFixer`] of the file input (without discontinuity flags, since nothing
//! jumps). Packets are sent at the time their PCR says, interpolated between PCRs, so the
//! outgoing bitrate is the rendered one and the clock runs at real time without drift. To
//! segmenters and players the slate is one endless, seamless program.
//!
//! Without an `ffmpeg` executable (`settings.ffmpeg_path` or `ffmpeg` in `PATH`) the source
//! fails with a reason starting with `unavailable:`; the registry retries with its backoff.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use gammity_config::model::{ImageAudioCodec, ImageInput};
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, TsChunk,
};
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket, set_pcr};
use gammity_ts::pcr::{PCR_HZ, Pcr};
use gammity_ts::pes::{PesHeader, encode_timestamp, stream_id};
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::InputError;
use crate::file::LoopFixer;

/// Length of the rendered loop. Three seconds hold whole frames of 25/30/50/60 fps video and
/// of 48 kHz MP2 audio (24 ms frames); the loop has a keyframe every second.
pub const LOOP_SECONDS: u32 = 3;
/// Largest picture accepted from a file or URL.
pub const MAX_PICTURE_BYTES: usize = 16 * 1024 * 1024;
/// Largest rendered loop accepted from `ffmpeg`.
const MAX_LOOP_BYTES: usize = 64 * 1024 * 1024;
/// Longest a render (or a picture download) may take.
const RENDER_TIMEOUT: Duration = Duration::from_secs(60);
/// Packets per published chunk (matches the stream bus limit).
const PACKETS_PER_CHUNK: usize = 7;
/// Packets due within this margin go out together.
const SEND_AHEAD: Duration = Duration::from_millis(2);
/// When the schedule is this far behind real time, the clock is reset instead of bursting.
const MAX_LAG: Duration = Duration::from_millis(250);
/// Longest PCR interval the loop leaves at its wrap (TR 101 290 allows 40 ms).
const MAX_PCR_INTERVAL: Duration = Duration::from_millis(35);
/// Timestamps are 33 bits.
const TS_WRAP: u64 = 1 << 33;
/// 90 kHz clock.
const HZ_90K: u64 = 90_000;

/// Counters of an image source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct ImageStats {
    /// Times `ffmpeg` rendered the loop.
    pub renders: Counter,
    /// Completed passes over the loop.
    pub loops: Counter,
}

/// Where the picture comes from.
#[derive(Debug, Clone)]
enum Picture {
    Path(PathBuf),
    Url(String),
}

/// Creates image sources from an [`ImageInput`].
#[derive(Debug, Clone)]
pub struct ImageFactory {
    input: ImageInput,
    picture: Picture,
    ffmpeg: Option<String>,
    key: SourceKey,
    stats: Arc<ImageStats>,
    /// The rendered loop, shared by every source this factory creates.
    rendered: Arc<Mutex<Option<Arc<RenderedLoop>>>>,
}

impl ImageFactory {
    /// Validates the input and builds the factory. `ffmpeg` is `settings.ffmpeg_path` (a path,
    /// or a program name looked up in `PATH`); `None` looks up `ffmpeg`. Nothing is rendered
    /// until the source starts.
    pub fn new(input: &ImageInput, ffmpeg: Option<&str>) -> Result<Self, InputError> {
        let picture = match (&input.path, &input.url) {
            (Some(p), None) if !p.trim().is_empty() => Picture::Path(
                std::path::absolute(p)
                    .map_err(|e| InputError::Invalid(format!("invalid path: {e}")))?,
            ),
            (None, Some(u)) if u.starts_with("http://") || u.starts_with("https://") => {
                Picture::Url(u.clone())
            }
            _ => {
                return Err(InputError::Invalid(
                    "an image input needs either a path or an http(s) url".into(),
                ));
            }
        };
        if !input.width.is_multiple_of(2)
            || !input.height.is_multiple_of(2)
            || input.width < 16
            || input.height < 16
        {
            return Err(InputError::Invalid(
                "width and height must be even and at least 16".into(),
            ));
        }
        let mut hasher = std::hash::DefaultHasher::new();
        input.text.hash(&mut hasher);
        let options = format!(
            "{}x{}@{} {}k a={} t={:016x}",
            input.width,
            input.height,
            input.fps,
            input.video_bitrate_kbps,
            match (input.audio, input.audio_codec) {
                (false, _) => "none",
                (true, ImageAudioCodec::Mp2) => "mp2",
                (true, ImageAudioCodec::Aac) => "aac",
            },
            hasher.finish()
        );
        let key = match &picture {
            // A local path and render options: nothing secret.
            Picture::Path(p) => SourceKey::public(format!("image://{} {options}", p.display())),
            // A URL may carry credentials; the display form drops them.
            Picture::Url(u) => SourceKey::new(format!("image+{u} {options}")),
        };
        Ok(Self {
            input: input.clone(),
            picture,
            ffmpeg: ffmpeg.map(str::to_owned),
            key,
            stats: Arc::new(ImageStats::default()),
            rendered: Arc::new(Mutex::new(None)),
        })
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<ImageStats> {
        Arc::clone(&self.stats)
    }
}

impl SourceFactory for ImageFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(ImageSource {
            factory: self.clone(),
        }))
    }
}

struct ImageSource {
    factory: ImageFactory,
}

#[async_trait]
impl Source for ImageSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        ctx.set_status(SourceStatus::Connecting);
        let rendered = {
            let mut slot = self.factory.rendered.lock().await;
            match slot.as_ref() {
                Some(r) => Arc::clone(r),
                None => {
                    let r = tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return Ok(()),
                        r = tokio::time::timeout(RENDER_TIMEOUT, render(&self.factory)) => {
                            r.map_err(|_| SourceError::Other("rendering the picture timed out".into()))??
                        }
                    };
                    self.factory.stats.renders.inc();
                    let r = Arc::new(r);
                    *slot = Some(Arc::clone(&r));
                    r
                }
            }
        };
        ctx.set_status(SourceStatus::Running);
        play(&rendered, &ctx, &self.factory.stats).await;
        Ok(())
    }
}

/// Plays a transport stream file that was rendered as a loop (the fallback of a rendition of
/// an inline stream, AD-75a) on the continuous timeline of the image input: every pass moves
/// the timestamps on by the loop period, so a wrap is no discontinuity.
#[derive(Debug, Clone)]
pub struct LoopFileFactory {
    path: std::path::PathBuf,
    key: SourceKey,
    stats: Arc<ImageStats>,
}

impl LoopFileFactory {
    /// A loop of the file at `path`, shared under `key`.
    #[must_use]
    pub fn new(path: &Path, key: SourceKey) -> Self {
        Self {
            path: path.to_path_buf(),
            key,
            stats: Arc::new(ImageStats::default()),
        }
    }
}

impl SourceFactory for LoopFileFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(LoopFileSource {
            factory: self.clone(),
        }))
    }
}

struct LoopFileSource {
    factory: LoopFileFactory,
}

#[async_trait]
impl Source for LoopFileSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        ctx.set_status(SourceStatus::Connecting);
        let data = tokio::fs::read(&self.factory.path).await?;
        let rendered = RenderedLoop::from_ts(&Bytes::from(data)).map_err(SourceError::Other)?;
        ctx.set_status(SourceStatus::Running);
        play(&rendered, &ctx, &self.factory.stats).await;
        Ok(())
    }
}

// ---- rendering --------------------------------------------------------------------------

/// Finds the `ffmpeg` executable: a configured path, a configured name in `PATH`, or `ffmpeg`.
pub fn find_ffmpeg(configured: Option<&str>) -> Option<PathBuf> {
    let configured = configured.map(str::trim).filter(|c| !c.is_empty());
    let name = configured.unwrap_or("ffmpeg");
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Whether `data` starts like a PNG or a JPEG file.
#[must_use]
pub fn is_png_or_jpeg(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1a\n") || data.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// A temporary picture file that is removed when dropped.
struct TempPicture(PathBuf);

impl Drop for TempPicture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Fetches the picture at `url` like an image input does (at most [`MAX_PICTURE_BYTES`]); the
/// error never contains the URL. For other users of a picture (the fallback renders of inline
/// transcoding, AD-75a).
///
/// # Errors
///
/// A message for people when the picture cannot be fetched or is too large.
pub async fn fetch_picture_bytes(url: &str) -> Result<Vec<u8>, String> {
    fetch_picture(url).await.map_err(|e| match e {
        SourceError::Other(m) => m,
        other => other.to_string(),
    })
}

async fn fetch_picture(url: &str) -> Result<Vec<u8>, SourceError> {
    crate::http_ts::install_crypto_provider();
    let client = reqwest::Client::builder()
        .user_agent(gammity_core::USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| SourceError::Other(format!("cannot build HTTP client: {e}")))?;
    let mut response = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        // The reqwest error may contain the URL with its credentials: keep only the kind.
        .map_err(|e| SourceError::Other(format!("cannot fetch the picture: {}", http_kind(&e))))?;
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| SourceError::Other(format!("cannot fetch the picture: {}", http_kind(&e))))?
    {
        if data.len() + chunk.len() > MAX_PICTURE_BYTES {
            return Err(SourceError::Other(format!(
                "the picture is larger than {MAX_PICTURE_BYTES} bytes"
            )));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

fn http_kind(e: &reqwest::Error) -> String {
    if let Some(status) = e.status() {
        format!("HTTP {status}")
    } else if e.is_timeout() {
        "timeout".into()
    } else if e.is_connect() {
        "connection failed".into()
    } else {
        "request failed".into()
    }
}

/// Escapes text for an ffmpeg filter option value inside single quotes.
fn drawtext_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            // A quote cannot be escaped inside quotes: close, escape, reopen.
            '\'' => out.push_str("'\\''"),
            '\\' => out.push_str("\\\\"),
            ':' => out.push_str("\\:"),
            '%' => out.push_str("\\%"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The `ffmpeg` arguments that render the loop of `input` from `picture`.
fn ffmpeg_args(input: &ImageInput, picture: &Path) -> Vec<String> {
    let (w, h, fps) = (input.width, input.height, input.fps.max(1));
    let mut args: Vec<String> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-loop",
        "1",
        "-framerate",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    args.push(fps.to_string());
    args.push("-i".into());
    args.push(picture.display().to_string());
    if input.audio {
        args.extend(
            ["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo"]
                .iter()
                .map(|s| (*s).to_owned()),
        );
    }
    let mut filter = format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,\
         pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p"
    );
    if let Some(text) = input.text.as_deref().filter(|t| !t.trim().is_empty()) {
        let size = (h / 14).max(12);
        filter.push_str(&format!(
            ",drawtext=text='{}':fontcolor=white:fontsize={size}:x=(w-text_w)/2:y=h-text_h-{}:\
             box=1:boxcolor=black@0.6:boxborderw={}",
            drawtext_escape(text),
            size,
            size / 3
        ));
    }
    let kbps = input.video_bitrate_kbps;
    let gop = fps.to_string();
    args.extend([
        "-t".into(),
        LOOP_SECONDS.to_string(),
        "-vf".into(),
        filter,
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "veryfast".into(),
        "-tune".into(),
        "stillimage".into(),
        "-profile:v".into(),
        "main".into(),
        "-bf".into(),
        "0".into(),
        "-g".into(),
        gop.clone(),
        "-keyint_min".into(),
        gop,
        "-sc_threshold".into(),
        "0".into(),
        "-b:v".into(),
        format!("{kbps}k"),
        "-maxrate".into(),
        format!("{kbps}k"),
        "-bufsize".into(),
        format!("{}k", kbps * 2),
        "-r".into(),
        fps.to_string(),
    ]);
    if input.audio {
        let codec = match input.audio_codec {
            ImageAudioCodec::Mp2 => "mp2",
            ImageAudioCodec::Aac => "aac",
        };
        args.extend(
            ["-c:a", codec, "-b:a", "64k", "-ar", "48000", "-ac", "2"]
                .iter()
                .map(|s| (*s).to_owned()),
        );
    }
    args.extend(
        [
            "-f",
            "mpegts",
            "-mpegts_service_type",
            "digital_tv",
            "-pcr_period",
            "40",
            // One audio frame per PES, so the loop period can be measured to the frame.
            "-pes_payload_size",
            "0",
            "pipe:1",
        ]
        .iter()
        .map(|s| (*s).to_owned()),
    );
    args
}

async fn render(factory: &ImageFactory) -> Result<RenderedLoop, SourceError> {
    let ffmpeg = find_ffmpeg(factory.ffmpeg.as_deref()).ok_or_else(|| {
        SourceError::Other(
            "unavailable: ffmpeg was not found (settings.ffmpeg_path or ffmpeg in PATH)".into(),
        )
    })?;
    let mut _temp = None;
    let path = match &factory.picture {
        Picture::Path(p) => {
            let mut head = [0u8; 8];
            let mut file = tokio::fs::File::open(p)
                .await
                .map_err(|e| SourceError::Other(format!("cannot open {}: {e}", p.display())))?;
            let n = file.read(&mut head).await?;
            if !is_png_or_jpeg(&head[..n]) {
                return Err(SourceError::Other(format!(
                    "{} is not a PNG or JPEG picture",
                    p.display()
                )));
            }
            p.clone()
        }
        Picture::Url(u) => {
            let data = fetch_picture(u).await?;
            if !is_png_or_jpeg(&data) {
                return Err(SourceError::Other(
                    "the picture at the url is not a PNG or JPEG picture".into(),
                ));
            }
            let path = std::env::temp_dir().join(format!(
                "gammity-image-{}-{:016x}.img",
                std::process::id(),
                rand_suffix()
            ));
            tokio::fs::write(&path, &data).await?;
            _temp = Some(TempPicture(path.clone()));
            path
        }
    };
    let out = match run_ffmpeg(&ffmpeg, &ffmpeg_args(&factory.input, &path)).await {
        Ok(out) => out,
        // An ffmpeg without the drawtext filter (no libfreetype): the slate without its text
        // is better than no slate.
        Err(message)
            if factory.input.text.is_some() && message.contains("drawtext")
                || factory.input.text.is_some() && message.contains("Filter not found") =>
        {
            tracing::warn!(
                "image input: ffmpeg cannot draw text ({message}); rendering without the text"
            );
            let plain = ImageInput {
                text: None,
                ..factory.input.clone()
            };
            run_ffmpeg(&ffmpeg, &ffmpeg_args(&plain, &path))
                .await
                .map_err(|m| {
                    SourceError::Other(format!("ffmpeg could not render the picture: {m}"))
                })?
        }
        Err(message) => {
            return Err(SourceError::Other(format!(
                "ffmpeg could not render the picture: {message}"
            )));
        }
    };
    RenderedLoop::from_ts(&Bytes::from(out)).map_err(SourceError::Other)
}

/// Runs ffmpeg and returns its stdout, or the last line of its stderr on failure.
async fn run_ffmpeg(ffmpeg: &Path, args: &[String]) -> Result<Vec<u8>, String> {
    let mut child = tokio::process::Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("ffmpeg has no stdout")?;
    let mut stderr = child.stderr.take().ok_or("ffmpeg has no stderr")?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let (read_out, _) = tokio::join!(
        async {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = stdout.read(&mut buf).await?;
                if n == 0 {
                    return Ok::<(), std::io::Error>(());
                }
                if out.len() + n > MAX_LOOP_BYTES {
                    return Err(std::io::Error::other("ffmpeg output too large"));
                }
                out.extend_from_slice(&buf[..n]);
            }
        },
        async {
            // Read everything (a full pipe would block ffmpeg) but keep only the tail.
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                err.extend_from_slice(&buf[..n]);
                if err.len() > 8192 {
                    err.drain(..err.len() - 4096);
                }
            }
        }
    );
    read_out.map_err(|e| e.to_string())?;
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if status.success() {
        return Ok(out);
    }
    let message = String::from_utf8_lossy(&err);
    let line = message
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    Err(format!(
        "{status}: {}",
        line.chars().take(300).collect::<String>()
    ))
}

fn rand_suffix() -> u64 {
    use std::hash::BuildHasher;
    std::collections::hash_map::RandomState::new().hash_one(std::time::SystemTime::now())
}

// ---- the loop ---------------------------------------------------------------------------

/// A rendered loop: aligned TS packets, the send time of each packet within a pass and the
/// period by which every timestamp moves from one pass to the next.
#[derive(Debug)]
pub struct RenderedLoop {
    data: Bytes,
    /// Offset of each packet from the start of a pass.
    times: Vec<Duration>,
    /// Loop period in 90 kHz units.
    period_90k: u64,
    /// The PIDs whose payload units are PES packets (their PTS/DTS are moved).
    pes_pids: Vec<u16>,
}

impl RenderedLoop {
    /// Analyses a rendered TS: finds the PES PIDs, the span of their timestamps (the period)
    /// and the send time of every packet from the PCRs.
    pub fn from_ts(data: &Bytes) -> Result<Self, String> {
        let usable = data.len() - data.len() % TS_PACKET_SIZE;
        let data = data.slice(..usable);
        if data
            .as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .any(|p| p[0] != 0x47)
            || data.is_empty()
        {
            return Err("ffmpeg produced no aligned transport stream".into());
        }
        let video = video_loop(&data);
        let data = video.as_ref().map_or(data, |(trimmed, _)| trimmed.clone());
        let packets = data.as_chunks::<TS_PACKET_SIZE>().0;
        // Per PES PID: first decode time, last presentation time and the last PTS step.
        struct Track {
            pid: u16,
            first: u64,
            last_pts: u64,
            step: u64,
        }
        let mut tracks: Vec<Track> = Vec::new();
        let mut pcrs: Vec<(usize, u64)> = Vec::new();
        let mut pcr_pid = None;
        for (i, raw) in packets.iter().enumerate() {
            let p = TsPacket::new(raw);
            if let Some(pcr) = p.pcr()
                && pcr_pid.is_none_or(|x| x == p.pid())
            {
                pcr_pid = Some(p.pid());
                pcrs.push((i, pcr.to_27mhz()));
            }
            if !p.pusi() {
                continue;
            }
            let Some(payload) = p.payload() else {
                continue;
            };
            let Ok(header) = PesHeader::parse(payload) else {
                continue;
            };
            if !stream_id::has_optional_header(header.stream_id) {
                continue;
            }
            let Some(pts) = header.pts else {
                continue;
            };
            let decode = header.dts.unwrap_or(pts);
            match tracks.iter_mut().find(|t| t.pid == p.pid()) {
                Some(t) => {
                    if pts > t.last_pts {
                        t.step = pts - t.last_pts;
                        t.last_pts = pts;
                    }
                    t.first = t.first.min(decode);
                }
                None => tracks.push(Track {
                    pid: p.pid(),
                    first: decode.min(pts),
                    last_pts: pts,
                    step: 0,
                }),
            }
        }
        if tracks.is_empty() {
            return Err("the rendered stream has no timestamps".into());
        }
        let start = tracks.iter().map(|t| t.first).min().unwrap_or(0);
        let end = tracks
            .iter()
            .map(|t| t.last_pts + t.step.max(1))
            .max()
            .unwrap_or(0);
        let period_90k = video.map_or(end.saturating_sub(start), |(_, period)| period);
        if period_90k == 0 || period_90k > 60 * HZ_90K {
            return Err(format!("unusable loop period of {period_90k} ticks"));
        }
        let period = ticks_90k(period_90k);
        let (Some(&(first_i, first_pcr)), Some(&(last_i, last_pcr))) = (pcrs.first(), pcrs.last())
        else {
            return Err("the rendered stream has no PCR".into());
        };
        // Send times: PCR packets at their PCR, the others interpolated between them; before
        // the first PCR at 0, after the last one at the average rate of the loop.
        let to_time = |pcr: u64| ticks_27m(pcr.saturating_sub(first_pcr));
        let mut times = vec![Duration::ZERO; packets.len()];
        for pair in pcrs.windows(2) {
            let ((a, pa), (b, pb)) = (pair[0], pair[1]);
            let (ta, tb) = (to_time(pa), to_time(pb.max(pa)));
            for (k, slot) in times.iter_mut().enumerate().take(b + 1).skip(a) {
                let frac = (k - a) as f64 / (b - a).max(1) as f64;
                *slot = ta + (tb - ta).mul_f64(frac);
            }
        }
        let last_time = to_time(last_pcr);
        let per_packet = if last_i > first_i {
            last_time / u32::try_from(last_i - first_i).unwrap_or(u32::MAX)
        } else {
            period / u32::try_from(packets.len()).unwrap_or(u32::MAX).max(1)
        };
        let cap = period.saturating_sub(Duration::from_millis(1));
        for (k, slot) in times.iter_mut().enumerate().skip(last_i + 1) {
            let n = u32::try_from(k - last_i).unwrap_or(u32::MAX);
            *slot = (last_time + per_packet * n).min(cap);
        }
        // Monotonic and inside the pass.
        let mut floor = Duration::ZERO;
        for slot in &mut times {
            *slot = (*slot).clamp(floor, cap.max(floor));
            floor = *slot;
        }
        // The last PCR of a pass is followed by the first of the next one after
        // `period - last_time`, which is more than one PCR interval (the timestamps span a
        // frame more than the PCRs). PCR-only packets on the PCR PID fill that gap so the PCR
        // interval stays below 40 ms across the wrap.
        let mut out = data.clone();
        if let Some(pid) = pcr_pid {
            let gap = period.saturating_sub(last_time);
            if gap > MAX_PCR_INTERVAL {
                let extra = gap.as_nanos().div_ceil(MAX_PCR_INTERVAL.as_nanos()) - 1;
                let extra = u32::try_from(extra).unwrap_or(0).min(64);
                // A packet without payload repeats the counter of the PID's last packet.
                let cc = packets
                    .iter()
                    .rev()
                    .map(TsPacket::new)
                    .find(|p| p.pid() == pid)
                    .map_or(0, |p| p.cc());
                let mut joined = BytesMut::from(&data[..]);
                for j in 1..=extra {
                    let at = (last_time + gap * j / (extra + 1)).clamp(floor, cap.max(floor));
                    floor = at;
                    let ticks = u64::try_from(at.as_nanos() * 27 / 1000).unwrap_or(0);
                    joined.extend_from_slice(&pcr_only_packet(
                        pid,
                        cc,
                        Pcr::from_27mhz(first_pcr + ticks),
                    ));
                    times.push(at);
                }
                out = joined.freeze();
            }
        }
        Ok(Self {
            data: out,
            times,
            period_90k,
            pes_pids: tracks.iter().map(|t| t.pid).collect(),
        })
    }

    /// Loop period.
    #[must_use]
    pub fn period(&self) -> Duration {
        ticks_90k(self.period_90k)
    }

    /// Number of packets in one pass.
    #[must_use]
    pub fn packet_count(&self) -> usize {
        self.times.len()
    }

    /// Copies packets `from..to` of the loop for pass `pass`, with timestamps moved and
    /// counters continued by `fixer`.
    fn packets_for_pass(
        &self,
        from: usize,
        to: usize,
        offset_90k: u64,
        fixer: &mut LoopFixer,
    ) -> Bytes {
        let mut out = BytesMut::from(&self.data[from * TS_PACKET_SIZE..to * TS_PACKET_SIZE]);
        for packet in out.as_chunks_mut::<TS_PACKET_SIZE>().0 {
            if offset_90k != 0 {
                restamp(packet, offset_90k, &self.pes_pids);
            }
            fixer.process(packet);
        }
        out.freeze()
    }

    /// The whole loop as it goes out in pass `pass` (for tests): pass 0 is the rendered data
    /// with fresh counters.
    #[must_use]
    pub fn render_passes(&self, passes: u64) -> Vec<u8> {
        let mut fixer = LoopFixer::counters_only();
        let mut out = Vec::new();
        for pass in 0..passes {
            if pass > 0 {
                fixer.next_pass();
            }
            let offset = (pass * self.period_90k) % TS_WRAP;
            out.extend_from_slice(&self.packets_for_pass(
                0,
                self.packet_count(),
                offset,
                &mut fixer,
            ));
        }
        out
    }
}

/// A loop with video, as it is played: the period is the video's own span, from its first
/// picture to one frame after its last (by PTS). That is exactly the length the clip was
/// rendered at (a whole number of GOPs for a fallback), so pass after pass every keyframe
/// moves on by exactly that much and keeps its place in the GOP grid of the timeline. (The
/// span of every track, audio included, is longer: AAC frames do not end where the video
/// does and ffmpeg starts the audio a little earlier. Moving by that span shifted the
/// keyframes a little at every wrap, and with them the cuts of a ladder member.)
///
/// PES packets of the other tracks that start a whole period or more after their track's
/// first one would overlap the start of the next pass: they are left out (with the packets
/// that continue them), and the counters of those PIDs are renumbered. Packets with a PCR
/// are always kept. `None` without video (at least two pictures).
fn video_loop(data: &Bytes) -> Option<(Bytes, u64)> {
    let packets = data.as_chunks::<TS_PACKET_SIZE>().0;
    let pes_start = |p: &TsPacket<'_>| -> Option<(u8, u64)> {
        if !p.pusi() {
            return None;
        }
        let header = PesHeader::parse(p.payload()?).ok()?;
        if !stream_id::has_optional_header(header.stream_id) {
            return None;
        }
        Some((header.stream_id, header.pts?))
    };
    // The pictures of the first video PID.
    let mut video_pid = None;
    let mut pictures = Vec::new();
    for raw in packets {
        let p = TsPacket::new(raw);
        if let Some((sid, pts)) = pes_start(&p)
            && (0xE0..=0xEF).contains(&sid)
            && *video_pid.get_or_insert(p.pid()) == p.pid()
        {
            pictures.push(pts);
        }
    }
    pictures.sort_unstable();
    pictures.dedup();
    let frame = pictures.windows(2).map(|w| w[1] - w[0]).min()?;
    let first = *pictures.first()?;
    let period = pictures.last()? - first + frame;
    // The first PTS of every other PES track.
    let mut firsts: Vec<(u16, u64)> = Vec::new();
    for raw in packets {
        let p = TsPacket::new(raw);
        if Some(p.pid()) == video_pid {
            continue;
        }
        if let Some((_, pts)) = pes_start(&p) {
            match firsts.iter_mut().find(|(pid, _)| *pid == p.pid()) {
                Some((_, f)) => *f = (*f).min(pts),
                None => firsts.push((p.pid(), pts)),
            }
        }
    }
    let mut dropping: Vec<u16> = Vec::new();
    let mut trimmed: Vec<u16> = Vec::new();
    let mut kept = BytesMut::with_capacity(data.len());
    for raw in packets {
        let p = TsPacket::new(raw);
        let pid = p.pid();
        if let Some(&(_, track_first)) = firsts.iter().find(|(x, _)| *x == pid) {
            if let Some((_, pts)) = pes_start(&p) {
                let late = pts >= track_first + period;
                dropping.retain(|x| *x != pid);
                if late {
                    dropping.push(pid);
                }
            }
            if dropping.contains(&pid) && p.pcr().is_none() {
                if !trimmed.contains(&pid) {
                    trimmed.push(pid);
                }
                continue;
            }
        }
        kept.extend_from_slice(raw);
    }
    // Counters of the trimmed PIDs: on from the first packet, as if nothing was left out.
    let mut last: Vec<(u16, u8)> = Vec::new();
    for packet in kept.as_chunks_mut::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(packet);
        let pid = p.pid();
        if !trimmed.contains(&pid) {
            continue;
        }
        let payload = p.has_payload();
        let cc = match last.iter_mut().find(|(x, _)| *x == pid) {
            None => {
                last.push((pid, p.cc()));
                continue;
            }
            Some((_, prev)) => {
                if payload {
                    *prev = (*prev + 1) & 0x0F;
                }
                *prev
            }
        };
        packet[3] = (packet[3] & 0xF0) | cc;
    }
    Some((kept.freeze(), period))
}

/// An adaptation-field-only packet carrying `pcr`.
fn pcr_only_packet(pid: u16, cc: u8, pcr: Pcr) -> [u8; TS_PACKET_SIZE] {
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    p[0] = 0x47;
    p[1] = ((pid >> 8) & 0x1F) as u8;
    p[2] = (pid & 0xFF) as u8;
    p[3] = 0x20 | (cc & 0x0F);
    p[4] = 183;
    p[5] = 0x10;
    p[6..12].copy_from_slice(&pcr.to_bytes());
    p
}

fn ticks_90k(ticks: u64) -> Duration {
    // 1 tick = 100000/9 ns.
    Duration::from_nanos(ticks.saturating_mul(100_000) / 9)
}

fn ticks_27m(ticks: u64) -> Duration {
    Duration::from_nanos(ticks.saturating_mul(1000) / (PCR_HZ / 1_000_000))
}

/// Moves the PCR and (on PES PIDs) the PTS/DTS of one packet by `offset_90k`.
fn restamp(packet: &mut [u8; TS_PACKET_SIZE], offset_90k: u64, pes_pids: &[u16]) {
    let view = TsPacket::new(packet);
    let pid = view.pid();
    if let Some(pcr) = view.pcr() {
        let moved = Pcr::from_27mhz(pcr.to_27mhz() + offset_90k * 300);
        let _ = set_pcr(packet, moved);
    }
    let view = TsPacket::new(packet);
    if !view.pusi() || !pes_pids.contains(&pid) {
        return;
    }
    let Some(payload) = view.payload() else {
        return;
    };
    let start = TS_PACKET_SIZE - payload.len();
    let Ok(header) = PesHeader::parse(payload) else {
        return;
    };
    // Optional header fields start 9 bytes into the PES packet: PTS, then DTS.
    let fields = start + 9;
    if let Some(pts) = header.pts {
        let prefix = if header.dts.is_some() { 0b0011 } else { 0b0010 };
        packet[fields..fields + 5]
            .copy_from_slice(&encode_timestamp(prefix, (pts + offset_90k) % TS_WRAP));
    }
    if let Some(dts) = header.dts {
        packet[fields + 5..fields + 10]
            .copy_from_slice(&encode_timestamp(0b0001, (dts + offset_90k) % TS_WRAP));
    }
}

/// Plays the loop until cancelled.
async fn play(rendered: &RenderedLoop, ctx: &SourceCtx, stats: &ImageStats) {
    let n = rendered.packet_count();
    let period = rendered.period();
    let mut fixer = LoopFixer::counters_only();
    let mut pass_start = Instant::now();
    let mut offset_90k = 0u64;
    let mut i = 0usize;
    loop {
        if i == n {
            i = 0;
            pass_start += period;
            offset_90k = (offset_90k + rendered.period_90k) % TS_WRAP;
            fixer.next_pass();
            stats.loops.inc();
        }
        let now = Instant::now();
        if pass_start + rendered.times[i] + MAX_LAG < now {
            // Fell far behind (a stalled runtime): continue from here instead of bursting.
            pass_start = now - rendered.times[i];
        }
        let due = pass_start + rendered.times[i];
        if due > now + SEND_AHEAD {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return,
                () = tokio::time::sleep_until(due) => {}
            }
        } else if ctx.cancel.is_cancelled() {
            return;
        }
        let limit = Instant::now() + SEND_AHEAD;
        let mut end = i + 1;
        while end < n && end - i < PACKETS_PER_CHUNK && pass_start + rendered.times[end] <= limit {
            end += 1;
        }
        let data = rendered.packets_for_pass(i, end, offset_90k, &mut fixer);
        ctx.publish(TsChunk::new_unchecked(data, std::time::Instant::now()));
        i = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_drawtext() {
        assert_eq!(drawtext_escape("No signal"), "No signal");
        assert_eq!(drawtext_escape("a:b'c%\\"), "a\\:b'\\''c\\%\\\\");
        assert_eq!(drawtext_escape("x\ny"), "xy");
    }

    #[test]
    fn picture_magic() {
        assert!(is_png_or_jpeg(b"\x89PNG\r\n\x1a\nrest"));
        assert!(is_png_or_jpeg(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(!is_png_or_jpeg(b"GIF89a"));
        assert!(!is_png_or_jpeg(b""));
    }

    fn input(extra: &serde_json::Value) -> ImageInput {
        let mut v = serde_json::json!({ "id": "slate", "path": "/x/slate.png" });
        for (k, val) in extra.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn arguments_have_no_shell_and_follow_the_options() {
        let i =
            input(&serde_json::json!({ "text": "No: signal", "audio_codec": "aac", "fps": 30 }));
        let args = ffmpeg_args(&i, Path::new("/x/slate.png"));
        let joined = args.join(" ");
        assert!(joined.contains("-loop 1 -framerate 30 -i /x/slate.png"));
        assert!(joined.contains("anullsrc=r=48000:cl=stereo"));
        assert!(joined.contains("-c:a aac"));
        assert!(joined.contains("drawtext=text='No\\: signal'"));
        assert!(joined.contains("-g 30"));
        assert!(joined.ends_with(
            "-f mpegts -mpegts_service_type digital_tv -pcr_period 40 -pes_payload_size 0 pipe:1"
        ));
        let silent = ffmpeg_args(
            &input(&serde_json::json!({ "audio": false })),
            Path::new("/p.png"),
        );
        assert!(!silent.iter().any(|a| a.contains("anullsrc") || a == "-c:a"));
    }

    #[test]
    fn keys_follow_the_options_and_hide_url_credentials() {
        let a = ImageFactory::new(&input(&serde_json::json!({})), None).unwrap();
        let b = ImageFactory::new(&input(&serde_json::json!({ "text": "x" })), None).unwrap();
        assert_ne!(a.key(), b.key());
        assert!(
            a.key()
                .display()
                .starts_with("image:///x/slate.png 1280x720@25 300k a=mp2")
        );
        let u: ImageInput = serde_json::from_value(serde_json::json!({
            "id": "s", "url": "https://user:pw@img.example.test/a.png?token=t"
        }))
        .unwrap();
        let shown = ImageFactory::new(&u, None).unwrap().key().to_string();
        assert!(!shown.contains("pw") && !shown.contains("token"), "{shown}");
        let none: ImageInput = serde_json::from_value(serde_json::json!({ "id": "s" })).unwrap();
        assert!(ImageFactory::new(&none, None).is_err());
    }

    /// A minimal TS: PCR + PES on 0x100 at `fps`, `frames` frames.
    fn synthetic(frames: u64, fps: u64) -> Vec<u8> {
        let mut out = Vec::new();
        let step = HZ_90K / fps;
        for f in 0..frames {
            let pts = 1000 + f * step;
            let mut p = [0xFFu8; TS_PACKET_SIZE];
            p[0] = 0x47;
            p[1] = 0x41; // PUSI, PID 0x100
            p[2] = 0x00;
            p[3] = 0x30 | (f as u8 & 0x0F);
            p[4] = 7;
            p[5] = 0x10;
            p[6..12].copy_from_slice(&Pcr::from_27mhz(pts * 300).to_bytes());
            let pes = 12;
            p[pes..pes + 6].copy_from_slice(&[0, 0, 1, 0xE0, 0, 0]);
            p[pes + 6] = 0x80;
            p[pes + 7] = 0x80;
            p[pes + 8] = 5;
            p[pes + 9..pes + 14].copy_from_slice(&encode_timestamp(0b0010, pts));
            out.extend_from_slice(&p);
        }
        out
    }

    #[test]
    fn passes_continue_the_timeline_and_the_counters() {
        // 30 fps: PCRs 33 ms apart, so the wrap needs no extra PCR packet.
        let rendered = RenderedLoop::from_ts(&Bytes::from(synthetic(20, 30))).unwrap();
        // 20 frames of 3000 ticks: the period is the span plus one frame.
        assert_eq!(rendered.period_90k, 20 * 3000);
        assert_eq!(rendered.period(), Duration::from_nanos(666_666_666));
        let out = rendered.render_passes(3);
        let packets = out.as_chunks::<TS_PACKET_SIZE>().0;
        assert_eq!(packets.len(), 60);
        let mut last_pcr = None;
        let mut last_pts = None;
        for (k, raw) in packets.iter().enumerate() {
            let p = TsPacket::new(raw);
            assert_eq!(p.cc(), (k % 16) as u8, "counter continues");
            assert!(!p.discontinuity(), "no discontinuity flag");
            let pcr = p.pcr().unwrap().to_27mhz();
            if let Some(prev) = last_pcr {
                assert_eq!(pcr - prev, 3000 * 300, "PCR steps evenly across the wrap");
            }
            last_pcr = Some(pcr);
            let pts = PesHeader::parse(p.payload().unwrap()).unwrap().pts.unwrap();
            if let Some(prev) = last_pts {
                assert_eq!(pts - prev, 3000, "PTS steps evenly across the wrap");
            }
            last_pts = Some(pts);
        }
    }

    /// One PES packet on `pid` with stream id `sid` and `pts`, counter `cc`.
    fn pes_packet(pid: u16, sid: u8, pts: u64, cc: u8) -> [u8; TS_PACKET_SIZE] {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = 0x40 | ((pid >> 8) as u8 & 0x1F);
        p[2] = pid as u8;
        p[3] = 0x10 | (cc & 0x0F);
        p[4..10].copy_from_slice(&[0, 0, 1, sid, 0, 0]);
        p[10] = 0x80;
        p[11] = 0x80;
        p[12] = 5;
        p[13..18].copy_from_slice(&encode_timestamp(0b0010, pts));
        p
    }

    /// 10 frames of 25 fps video (PCR on the video PID) and AAC-like audio (1920 ticks a frame)
    /// that starts two frames before the video and runs past its end, as ffmpeg muxes a
    /// rendered fallback.
    fn clip_with_audio() -> Vec<u8> {
        let mut out = Vec::new();
        let v0 = 259_200;
        let mut a = v0 - 3_840;
        let mut acc = 0u8;
        for f in 0..10u64 {
            let pts = v0 + f * 3_600;
            while a < pts + 3_600 + if f == 9 { 2 * 1_920 } else { 0 } {
                out.extend_from_slice(&pes_packet(0x101, 0xC0, a, acc));
                acc = acc.wrapping_add(1);
                a += 1_920;
            }
            let mut p = synthetic(1, 25);
            let raw = &mut p[..TS_PACKET_SIZE];
            raw[3] = 0x30 | (f as u8 & 0x0F);
            raw[6..12].copy_from_slice(&Pcr::from_27mhz((pts - 1_000) * 300).to_bytes());
            raw[21..26].copy_from_slice(&encode_timestamp(0b0010, pts));
            out.extend_from_slice(raw);
        }
        out
    }

    #[test]
    fn the_period_of_a_clip_with_video_is_the_video_and_its_audio_does_not_overlap_the_wrap() {
        let rendered = RenderedLoop::from_ts(&Bytes::from(clip_with_audio())).unwrap();
        // Exactly the ten frames: the keyframes stay on their grid pass after pass.
        assert_eq!(rendered.period_90k, 36_000);
        let out = rendered.render_passes(3);
        let (mut video, mut audio) = (Vec::new(), Vec::new());
        let mut cc: std::collections::HashMap<u16, u8> = std::collections::HashMap::new();
        for raw in out.as_chunks::<TS_PACKET_SIZE>().0 {
            let p = TsPacket::new(raw);
            if let Some(prev) = cc.insert(p.pid(), p.cc())
                && p.has_payload()
            {
                assert_eq!(
                    p.cc(),
                    (prev + 1) & 0x0F,
                    "counters stay valid on {}",
                    p.pid()
                );
            }
            let Some(pts) = p
                .payload()
                .and_then(|x| PesHeader::parse(x).ok())
                .and_then(|h| h.pts)
            else {
                continue;
            };
            match p.pid() {
                0x100 => video.push(pts),
                _ => audio.push(pts),
            }
        }
        assert_eq!(video.len(), 30);
        assert!(video.windows(2).all(|w| w[1] - w[0] == 3_600), "{video:?}");
        // The audio of a pass ends before the next pass starts it again (less than a frame of
        // overlap at most), and always moves forward.
        assert!(audio.windows(2).all(|w| w[1] > w[0]), "{audio:?}");
        let a0 = audio[0];
        for (k, w) in audio.windows(2).enumerate() {
            assert!(w[1] - w[0] <= 1_920, "{k}: {audio:?}");
        }
        assert!(audio.iter().all(|&x| x < a0 + 3 * 36_000));
    }

    /// A fallback-like clip from ffmpeg (10 s, a forced keyframe every 2 s, AAC audio): pass
    /// after pass the keyframes stay exactly on the 2 s grid of the first pass. Skipped
    /// without an ffmpeg with libx264.
    #[test]
    fn a_rendered_clip_keeps_its_keyframes_on_the_grid_across_wraps() {
        let Some(ffmpeg) = find_ffmpeg(None) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let out = std::env::temp_dir().join(format!("gammity-loop-grid-{}.ts", std::process::id()));
        let status = std::process::Command::new(ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25"])
            .args(["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo"])
            .args([
                "-t",
                "10",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "50",
            ])
            .args(["-force_key_frames", "expr:gte(t,n_forced*2)"])
            .args(["-c:a", "aac", "-f", "mpegts"])
            .arg(&out)
            .status();
        let data = std::fs::read(&out);
        let _ = std::fs::remove_file(&out);
        let (Ok(status), Ok(data)) = (status, data) else {
            eprintln!("skipped: ffmpeg could not render");
            return;
        };
        if !status.success() {
            eprintln!("skipped: ffmpeg could not render (no libx264?)");
            return;
        }
        let rendered = RenderedLoop::from_ts(&Bytes::from(data)).unwrap();
        assert_eq!(
            rendered.period_90k,
            10 * HZ_90K,
            "the loop is the video's 10 s"
        );
        let passes = rendered.render_passes(3);
        let mut keyframes = Vec::new();
        let mut video = Vec::new();
        for raw in passes.as_chunks::<TS_PACKET_SIZE>().0 {
            let p = TsPacket::new(raw);
            let Some(h) = p
                .payload()
                .filter(|_| p.pusi())
                .and_then(|x| PesHeader::parse(x).ok())
                .filter(|h| (0xE0..=0xEF).contains(&h.stream_id))
            else {
                continue;
            };
            let pts = h.pts.unwrap();
            video.push(pts);
            if p.adaptation_field().is_some_and(|a| a.random_access()) {
                keyframes.push(pts);
            }
        }
        assert_eq!(keyframes.len(), 15, "{keyframes:?}");
        let k0 = keyframes[0];
        for (k, &x) in keyframes.iter().enumerate() {
            assert_eq!(x, k0 + k as u64 * 2 * HZ_90K, "keyframe {k}: {keyframes:?}");
        }
        video.sort_unstable();
        assert!(
            video.windows(2).all(|w| w[1] - w[0] == 3_600),
            "even frames across the wraps"
        );
    }

    #[test]
    fn a_long_gap_at_the_wrap_gets_pcr_only_packets() {
        // 25 fps: 40 ms between the last PCR and the next pass, above the 35 ms limit.
        let rendered = RenderedLoop::from_ts(&Bytes::from(synthetic(20, 25))).unwrap();
        assert_eq!(rendered.packet_count(), 21, "one PCR-only packet");
        let out = rendered.render_passes(2);
        let packets = out.as_chunks::<TS_PACKET_SIZE>().0;
        let mut last_pcr: Option<u64> = None;
        let mut last_cc: Option<u8> = None;
        for raw in packets {
            let p = TsPacket::new(raw);
            let pcr = p.pcr().unwrap().to_27mhz();
            if let Some(prev) = last_pcr {
                assert!(pcr > prev);
                assert!(pcr - prev <= 40 * 27_000, "interval {}", pcr - prev);
            }
            last_pcr = Some(pcr);
            if let Some(prev) = last_cc {
                let want = if p.has_payload() {
                    (prev + 1) & 0x0F
                } else {
                    prev
                };
                assert_eq!(p.cc(), want, "counters stay valid");
            }
            last_cc = Some(p.cc());
        }
    }

    #[test]
    fn send_times_follow_the_pcr() {
        let rendered = RenderedLoop::from_ts(&Bytes::from(synthetic(10, 25))).unwrap();
        assert_eq!(rendered.times[0], Duration::ZERO);
        assert_eq!(rendered.times[5], Duration::from_millis(200));
        assert!(rendered.times.windows(2).all(|w| w[0] <= w[1]));
        assert!(*rendered.times.last().unwrap() < rendered.period());
    }

    #[test]
    fn rejects_garbage() {
        assert!(RenderedLoop::from_ts(&Bytes::from_static(b"nope")).is_err());
        let mut no_pes = synthetic(3, 25);
        for p in no_pes.as_chunks_mut::<TS_PACKET_SIZE>().0 {
            p[12] = 0x55;
        }
        assert!(RenderedLoop::from_ts(&Bytes::from(no_pes)).is_err());
    }
}
