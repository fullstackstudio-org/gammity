//! Test doubles for the manager: a fake worker that behaves like ffmpeg in the ways the
//! supervision cares about, a source lookup with hand-set facts, and capabilities that need no
//! ffmpeg. Used by this crate's tests and by the integration tests of the binary.
//!
//! The fake worker is an in-process task, not a process: it connects to the rendition sockets
//! the manager listens on, reads its stdin and, depending on its [`FakeMode`], echoes the input
//! to every rendition, hangs, exits, stops reading or fails like a missing GPU. It honours
//! `terminate` (unless it is stubborn) and `kill`, and counts itself in [`FakeLauncher::live`]
//! until its task has really ended, so tests can check that nothing is left behind.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_core::{BusTx, TsChunk};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::UnixStream;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::command::{SourceAudio, SourceFacts, SourceTracks};
use crate::probe::{Av1TsMux, Av1TsStatus, Capabilities, CodecEntry, CodecKind, FfmpegInfo};
use crate::source::{SourceLookup, SourceView};
use crate::worker::{
    ExitInfo, LaunchError, LaunchRequest, Launcher, WorkerProcess, WorkerStderr, WorkerStdin,
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a fake worker behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeMode {
    /// Connects every rendition, copies its stdin to all of them and reports speed 1.0.
    Echo,
    /// Like `Echo`, but reports the given speed in hundredths (`50` is 0.5x).
    EchoAtSpeed(u32),
    /// Like `Echo`, but ignores SIGTERM: only SIGKILL ends it.
    Stubborn,
    /// Connects and reads its stdin, but writes nothing.
    Hang,
    /// Exits at once with this code.
    Exit(i32),
    /// Connects, but never reads its stdin.
    Slow,
    /// Prints a GPU error and exits with code 1 (a permanent failure).
    DeviceError,
    /// Reads its stdin but never connects the renditions.
    NoConnect,
    /// Like `Echo` for `after_ms`, then prints `line` (a device error, say) and exits with 1:
    /// a GPU failing in the middle of a run.
    EchoThenFail {
        /// How long it delivers first.
        after_ms: u64,
        /// The stderr line it dies with.
        line: &'static str,
    },
    /// A capture worker (AD-74): prints the banner of a webcam with a sound card, then writes
    /// transport stream packets to every rendition on its own, whatever its stdin does.
    Capture,
    /// Like `Capture` for `after_ms`, then prints `line` (the device vanishing, say) and exits
    /// with 1.
    CaptureThenFail {
        /// How long it delivers first.
        after_ms: u64,
        /// The stderr line it dies with.
        line: &'static str,
    },
    /// Prints `line` and exits with code 1 at once (a device that is busy, say).
    Say(&'static str),
    /// Initialises for `ms` (as ffmpeg does while CUDA comes up: it neither reads its stdin
    /// nor opens its outputs), then behaves like `Echo`.
    SlowInit {
        /// How long the initialisation takes.
        ms: u64,
    },
}

/// One launch of a [`FakeLauncher`] with its times.
#[derive(Debug, Clone)]
pub struct LaunchRecord {
    /// What was launched.
    pub request: LaunchRequest,
    /// When it was launched.
    pub launched: Instant,
    /// When the worker finished initialising (connected its renditions); `None` before that
    /// or when it never did.
    pub ready: Option<Instant>,
}

impl LaunchRecord {
    /// The GPU index of a CUDA launch (`cuda=hw:N` in the arguments).
    #[must_use]
    pub fn cuda_device(&self) -> Option<String> {
        self.request
            .args
            .iter()
            .find_map(|a| a.strip_prefix("cuda=hw:").map(str::to_owned))
    }
}

/// What a capture worker prints when it has opened its devices (ffmpeg `-loglevel info`).
const CAPTURE_BANNER: &str = "\
Input #0, video4linux2,v4l2, from '/dev/video0':
  Duration: N/A, start: 1764587421.123456, bitrate: 147456 kb/s
  Stream #0:0: Video: rawvideo (YUY2 / 0x32595559), yuyv422, 1280x720, 147456 kb/s, 30 fps, 30 tbr, 1000k tbn
Input #1, alsa, from 'hw:1,0':
  Duration: N/A, start: 1764587421.456789, bitrate: 1536 kb/s
  Stream #1:0: Audio: pcm_s16le, 48000 Hz, stereo, s16, 1536 kb/s
Stream mapping:
  Stream #0:0 -> #0:0 (rawvideo (native) -> h264 (libx264))
Press [q] to stop, [?] for help
[libx264 @ 0x55d3a1c0] using cpu capabilities: MMX2 SSE2Fast
Output #0, mpegts, to 'unix:/run/gammity/x.sock':
  Stream #0:0: Video: h264 (libx264), yuv420p(tv, progressive), 1280x720, q=-1--1, 4000 kb/s, 30 fps, 90k tbn
";

#[derive(Debug, Default)]
struct FakeInner {
    script: Mutex<VecDeque<FakeMode>>,
    default: Mutex<Option<FakeMode>>,
    missing: Mutex<bool>,
    live: Arc<AtomicUsize>,
    launches: Mutex<Vec<LaunchRequest>>,
    history: Mutex<Vec<(LaunchRequest, Instant, Arc<Control>)>>,
    controls: Mutex<Vec<Arc<Control>>>,
    next_pid: AtomicU32,
    /// A scripted outage of every worker and when the first worker started.
    outage: Mutex<Option<(FakeOutage, Option<Instant>)>>,
}

/// An outage of the workers of a [`FakeLauncher`], counted from its first launch: workers
/// echo until `after_ms`, every launch until `after_ms + for_ms` exits at once, later ones
/// echo again. The multi-process tests use it to take a worker down (AD-75a).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeOutage {
    /// When the outage starts, milliseconds after the first launch.
    pub after_ms: u64,
    /// How long it lasts, milliseconds.
    pub for_ms: u64,
}

/// Starts fake workers; see the module docs.
#[derive(Debug, Clone, Default)]
pub struct FakeLauncher {
    inner: Arc<FakeInner>,
}

impl FakeLauncher {
    /// A launcher whose workers behave like `mode` unless a scripted mode is queued.
    #[must_use]
    pub fn new(mode: FakeMode) -> Self {
        let l = Self::default();
        *lock(&l.inner.default) = Some(mode);
        l
    }

    /// The next launch behaves like `mode` (queued in order).
    pub fn push(&self, mode: FakeMode) {
        lock(&self.inner.script).push_back(mode);
    }

    /// Changes the mode of later launches.
    pub fn set_default(&self, mode: FakeMode) {
        *lock(&self.inner.default) = Some(mode);
    }

    /// Makes launches fail as if the binary did not exist (`true`) or work again.
    pub fn set_missing(&self, missing: bool) {
        *lock(&self.inner.missing) = missing;
    }

    /// Fake workers whose task has not ended yet.
    #[must_use]
    pub fn live(&self) -> usize {
        self.inner.live.load(Ordering::SeqCst)
    }

    /// Every launch so far.
    #[must_use]
    pub fn launches(&self) -> Vec<LaunchRequest> {
        lock(&self.inner.launches).clone()
    }

    /// Every launch so far with its launch and ready times.
    #[must_use]
    pub fn history(&self) -> Vec<LaunchRecord> {
        lock(&self.inner.history)
            .iter()
            .map(|(request, launched, control)| LaunchRecord {
                request: request.clone(),
                launched: *launched,
                ready: *lock(&control.ready),
            })
            .collect()
    }

    /// Takes the workers down for a while (see [`FakeOutage`]).
    pub fn set_outage(&self, outage: FakeOutage) {
        *lock(&self.inner.outage) = Some((outage, None));
    }

    /// The mode of a launch now under the outage, if one is set.
    fn outage_mode(&self) -> Option<FakeMode> {
        let mut guard = lock(&self.inner.outage);
        let (outage, first) = guard.as_mut()?;
        let now = Instant::now();
        let t0 = *first.get_or_insert(now);
        let start = t0 + Duration::from_millis(outage.after_ms);
        let end = start + Duration::from_millis(outage.for_ms);
        if now < start {
            Some(FakeMode::EchoThenFail {
                after_ms: u64::try_from((start - now).as_millis()).unwrap_or(u64::MAX),
                line: "fake outage: the worker dies",
            })
        } else if now < end {
            Some(FakeMode::Exit(1))
        } else {
            None
        }
    }

    /// Kills every running fake worker as `kill -9` would.
    pub fn kill_all(&self) {
        for c in lock(&self.inner.controls).drain(..) {
            c.kill.cancel();
        }
    }
}

impl Launcher for FakeLauncher {
    fn launch(&self, request: &LaunchRequest) -> Result<Box<dyn WorkerProcess>, LaunchError> {
        if *lock(&self.inner.missing) {
            return Err(LaunchError::NotFound(request.program.display().to_string()));
        }
        lock(&self.inner.launches).push(request.clone());
        let scripted = lock(&self.inner.script).pop_front();
        let mode = scripted
            .or_else(|| self.outage_mode())
            .or(*lock(&self.inner.default))
            .unwrap_or(FakeMode::Echo);
        let (stdin_w, stdin_r) = tokio::io::duplex(64 * 1024);
        let (stderr_w, stderr_r) = tokio::io::duplex(16 * 1024);
        let control = Arc::new(Control {
            term: CancellationToken::new(),
            kill: CancellationToken::new(),
            ready: Mutex::new(None),
        });
        lock(&self.inner.history).push((request.clone(), Instant::now(), Arc::clone(&control)));
        {
            let mut controls = lock(&self.inner.controls);
            controls.retain(|c| !c.kill.is_cancelled());
            controls.push(Arc::clone(&control));
        }
        let (exit_tx, exit_rx) = watch::channel(None);
        self.inner.live.fetch_add(1, Ordering::SeqCst);
        let live = LiveGuard(Arc::clone(&self.inner.live));
        tokio::spawn(body(
            mode,
            request.outputs.clone(),
            stdin_r,
            stderr_w,
            Arc::clone(&control),
            exit_tx,
            live,
        ));
        Ok(Box::new(FakeProcess {
            pid: 100_000 + self.inner.next_pid.fetch_add(1, Ordering::Relaxed),
            stdin: Some(stdin_w),
            stderr: Some(stderr_r),
            control,
            exit: exit_rx,
        }))
    }
}

#[derive(Debug)]
struct Control {
    term: CancellationToken,
    kill: CancellationToken,
    /// When the worker finished initialising.
    ready: Mutex<Option<Instant>>,
}

struct LiveGuard(Arc<AtomicUsize>);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug)]
struct FakeProcess {
    pid: u32,
    stdin: Option<DuplexStream>,
    stderr: Option<DuplexStream>,
    control: Arc<Control>,
    exit: watch::Receiver<Option<ExitInfo>>,
}

#[async_trait]
impl WorkerProcess for FakeProcess {
    fn id(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn take_stdin(&mut self) -> Option<WorkerStdin> {
        self.stdin.take().map(|s| Box::new(s) as WorkerStdin)
    }

    fn take_stderr(&mut self) -> Option<WorkerStderr> {
        self.stderr.take().map(|s| Box::new(s) as WorkerStderr)
    }

    fn terminate(&mut self) {
        self.control.term.cancel();
    }

    fn kill(&mut self) {
        self.control.kill.cancel();
    }

    async fn wait(&mut self) -> io::Result<ExitInfo> {
        loop {
            if let Some(info) = *self.exit.borrow_and_update() {
                return Ok(info);
            }
            if self.exit.changed().await.is_err() {
                return Err(io::Error::other("the fake worker vanished"));
            }
        }
    }
}

impl Drop for FakeProcess {
    fn drop(&mut self) {
        self.control.kill.cancel();
    }
}

const CODE: fn(i32) -> ExitInfo = |code| ExitInfo {
    code: Some(code),
    signal: None,
};
const KILLED: ExitInfo = ExitInfo {
    code: None,
    signal: Some(9),
};

async fn say(stderr: &mut DuplexStream, text: &str) {
    let _ = tokio::time::timeout(
        Duration::from_millis(100),
        stderr.write_all(text.as_bytes()),
    )
    .await;
}

async fn body(
    mode: FakeMode,
    outputs: Vec<PathBuf>,
    mut stdin: DuplexStream,
    mut stderr: DuplexStream,
    control: Arc<Control>,
    exit: watch::Sender<Option<ExitInfo>>,
    _live: LiveGuard,
) {
    let info = run(mode, &outputs, &mut stdin, &mut stderr, &control).await;
    let _ = exit.send(Some(info));
}

async fn run(
    mode: FakeMode,
    outputs: &[PathBuf],
    stdin: &mut DuplexStream,
    stderr: &mut DuplexStream,
    control: &Control,
) -> ExitInfo {
    let stubborn = mode == FakeMode::Stubborn;
    match mode {
        FakeMode::SlowInit { ms } => {
            tokio::select! {
                () = control.kill.cancelled() => return KILLED,
                () = control.term.cancelled() => return CODE(255),
                () = tokio::time::sleep(Duration::from_millis(ms)) => {}
            }
        }
        FakeMode::Exit(code) => {
            say(stderr, "fake: exiting\n").await;
            return CODE(code);
        }
        FakeMode::DeviceError => {
            say(stderr, "[h264_nvenc @ 0x1] Cannot load libcuda.so.1\n").await;
            return CODE(1);
        }
        FakeMode::Say(line) => {
            say(stderr, &format!("{line}\n")).await;
            return CODE(1);
        }
        _ => {}
    }
    let mut sockets = Vec::new();
    if mode != FakeMode::NoConnect {
        for path in outputs {
            match UnixStream::connect(path).await {
                Ok(s) => sockets.push(s),
                Err(e) => {
                    say(
                        stderr,
                        &format!("fake: cannot connect {}: {e}\n", path.display()),
                    )
                    .await;
                    return CODE(1);
                }
            }
        }
    }
    *lock(&control.ready) = Some(Instant::now());
    let speed = match mode {
        FakeMode::EchoAtSpeed(s) => f64::from(s) / 100.0,
        _ => 1.0,
    };
    let echo = matches!(
        mode,
        FakeMode::Echo
            | FakeMode::EchoAtSpeed(_)
            | FakeMode::Stubborn
            | FakeMode::EchoThenFail { .. }
            | FakeMode::SlowInit { .. }
    );
    let generate = matches!(mode, FakeMode::Capture | FakeMode::CaptureThenFail { .. });
    if generate {
        say(stderr, CAPTURE_BANNER).await;
    }
    let fail_at = match mode {
        FakeMode::EchoThenFail { after_ms, line }
        | FakeMode::CaptureThenFail { after_ms, line } => Some((
            tokio::time::Instant::now() + Duration::from_millis(after_ms),
            line,
        )),
        _ => None,
    };
    let mut buf = vec![0_u8; 32 * 1024];
    let mut frames = 0_u64;
    let mut progress = tokio::time::interval(Duration::from_millis(200));
    let mut generated = tokio::time::interval(Duration::from_millis(20));
    let mut counter = 0_u8;
    loop {
        let term = async {
            if stubborn {
                std::future::pending::<()>().await;
            } else {
                control.term.cancelled().await;
            }
        };
        let read = async {
            if mode == FakeMode::Slow || generate {
                std::future::pending::<io::Result<usize>>().await
            } else {
                stdin.read(&mut buf).await
            }
        };
        let fail = async {
            match fail_at {
                Some((at, _)) => tokio::time::sleep_until(at).await,
                None => std::future::pending::<()>().await,
            }
        };
        let n = tokio::select! {
            () = control.kill.cancelled() => return KILLED,
            () = term => return CODE(255),
            () = fail => {
                if let Some((_, line)) = fail_at {
                    say(stderr, &format!("{line}\n")).await;
                }
                return CODE(1);
            }
            _ = generated.tick(), if generate => {
                // Seven packets of one PID with a running continuity counter.
                let mut data = Vec::with_capacity(7 * 188);
                for _ in 0..7 {
                    let mut packet = [0xFF_u8; 188];
                    packet[0] = 0x47;
                    packet[1] = 0x01;
                    packet[2] = 0x00;
                    packet[3] = 0x10 | (counter & 0x0F);
                    counter = counter.wrapping_add(1);
                    data.extend_from_slice(&packet);
                }
                for s in &mut sockets {
                    let w = tokio::select! {
                        () = control.kill.cancelled() => return KILLED,
                        w = s.write_all(&data) => w,
                    };
                    if w.is_err() {
                        say(stderr, "fake: broken pipe\n").await;
                        return CODE(1);
                    }
                }
                continue;
            }
            _ = progress.tick() => {
                if echo || generate {
                    frames += 5;
                    say(stderr, &format!("frame={frames}\nfps=25\nspeed={speed}x\nprogress=continue\n")).await;
                }
                continue;
            }
            n = read => n,
        };
        let n = match n {
            Ok(0) | Err(_) => return CODE(0),
            Ok(n) => n,
        };
        if !echo {
            continue;
        }
        let data = buf.get(..n).unwrap_or_default();
        for s in &mut sockets {
            let w = tokio::select! {
                () = control.kill.cancelled() => return KILLED,
                w = s.write_all(data) => w,
            };
            if w.is_err() {
                say(stderr, "fake: broken pipe\n").await;
                return CODE(1);
            }
        }
    }
}

/// Capabilities of an ffmpeg with the software encoders and filters, without probing.
#[must_use]
pub fn capabilities() -> Capabilities {
    let entry = |kind: CodecKind| {
        move |name: &str| CodecEntry {
            name: name.to_owned(),
            kind,
            description: String::new(),
        }
    };
    Capabilities {
        probed_at_ms: 0,
        took_ms: 0,
        ffmpeg: FfmpegInfo {
            path: Some("/fake/ffmpeg".into()),
            version: Some("8.0".into()),
            error: None,
        },
        encoders: ["libx264", "libx265", "mpeg2video"]
            .map(entry(CodecKind::Video))
            .into_iter()
            .chain(["aac", "mp2", "ac3", "libopus"].map(entry(CodecKind::Audio)))
            .collect(),
        decoders: Vec::new(),
        filters: [
            "bwdif", "yadif", "scale", "pad", "crop", "fps", "setsar", "aformat", "volume",
            "loudnorm", "asplit",
        ]
        .map(String::from)
        .to_vec(),
        hwaccels: Vec::new(),
        options: Default::default(),
        devices: Vec::new(),
        tests: Vec::new(),
        device_tests: Vec::new(),
        av1_ts: Av1TsMux {
            status: Av1TsStatus::Untested,
            encoder: None,
            detail: None,
        },
    }
}

/// [`capabilities`] plus `n` NVIDIA GPUs (`nvidia:0`..) whose NVENC tests passed, each with
/// `memory_mb` of video memory, and the CUDA filters.
#[must_use]
pub fn nvidia_capabilities(n: u32, memory_mb: u64) -> Capabilities {
    use crate::probe::{EncodeTest, EncoderFamily, GpuDevice, GpuVendor};
    let mut caps = capabilities();
    for name in ["h264_nvenc", "hevc_nvenc"] {
        caps.encoders.push(CodecEntry {
            name: name.into(),
            kind: CodecKind::Video,
            description: String::new(),
        });
    }
    caps.filters
        .extend(["scale_cuda", "bwdif_cuda", "pad_cuda", "hwupload"].map(String::from));
    for i in 0..n {
        let id = format!("nvidia:{i}");
        for name in ["h264_nvenc", "hevc_nvenc"] {
            caps.tests.push(EncodeTest {
                device: id.clone(),
                family: EncoderFamily::Nvenc,
                codec: name[..4].into(),
                encoder: name.into(),
                ok: true,
                error: None,
                took_ms: 1,
            });
        }
        caps.devices.push(GpuDevice {
            id,
            vendor: GpuVendor::Nvidia,
            name: Some("NVIDIA T4".into()),
            index: Some(i),
            render_node: None,
            memory_mb: Some(memory_mb),
            driver: None,
            source: "nvidia-smi".into(),
            note: None,
        });
    }
    caps
}

/// The fake transcoding backend of a process (`GAMMITY_TRANSCODE_BACKEND=fake:<json>`, tests
/// only): capabilities that need no ffmpeg (software encoders and `gpus` NVIDIA GPUs with
/// NVENC) and workers that echo their input to every rendition.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FakeBackend {
    /// NVIDIA GPUs (`nvidia:0`..) whose NVENC tests pass.
    pub gpus: u32,
    /// Video memory of each, MiB (default 8192).
    pub memory_mb: Option<u64>,
    /// Takes the workers down for a while (see [`FakeOutage`]).
    pub outage: Option<FakeOutage>,
}

impl FakeBackend {
    /// Parses the text after `fake:` (a JSON object, `{}` for software only).
    ///
    /// # Errors
    /// A message for people when the text is not a valid scenario.
    pub fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("not a valid fake transcoding backend: {e}"))
    }

    /// The capabilities of the fake node.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        let mut caps = if self.gpus == 0 {
            capabilities()
        } else {
            nvidia_capabilities(self.gpus, self.memory_mb.unwrap_or(8192))
        };
        // The software encoders pass their test on the CPU.
        for (encoder, codec) in [("libx264", "h264"), ("libx265", "hevc")] {
            caps.tests.push(crate::probe::EncodeTest {
                device: "cpu".into(),
                family: crate::probe::EncoderFamily::Software,
                codec: codec.into(),
                encoder: encoder.into(),
                ok: true,
                error: None,
                took_ms: 1,
            });
        }
        caps
    }

    /// The launcher: every worker echoes (except during the scripted outage).
    #[must_use]
    pub fn launcher(&self) -> FakeLauncher {
        let l = FakeLauncher::new(FakeMode::Echo);
        if let Some(outage) = self.outage {
            l.set_outage(outage);
        }
        l
    }

    /// The runner of the fallback renders (AD-75a): see [`FakeFallbackRunner`].
    #[must_use]
    pub fn fallback_runner(&self) -> FakeFallbackRunner {
        FakeFallbackRunner
    }
}

/// Renders fallbacks without ffmpeg (AD-75a): every command copies its input transport stream
/// (the first `-i` that names a `.ts` file) to its output (the last argument), so a looping
/// `file` fallback "renders" to itself; a picture cannot be rendered and fails, which is the
/// render-failure path of the tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct FakeFallbackRunner;

#[async_trait]
impl crate::fallback::FallbackRunner for FakeFallbackRunner {
    async fn run(&self, _program: &std::path::Path, args: &[String]) -> Result<(), String> {
        // Inputs and outputs are `file:` URLs.
        let unfile = |a: &String| a.strip_prefix("file:").unwrap_or(a).to_owned();
        let input = args
            .iter()
            .position(|a| a == "-i")
            .and_then(|i| args.get(i + 1))
            .map(unfile)
            .ok_or("no input")?;
        let output = args.last().map(unfile).ok_or("no output")?;
        let (input, output) = (&input, &output);
        if !std::path::Path::new(input)
            .extension()
            .is_some_and(|x| x == "ts")
        {
            return Err(format!("the fake backend cannot render {input}"));
        }
        std::fs::copy(input, output)
            .map(|_| ())
            .map_err(|e| format!("{input}: {e}"))
    }
}

/// Facts of a simple source: video on PID 256, one audio track on 257.
#[must_use]
pub fn facts() -> SourceFacts {
    SourceFacts {
        pnr: Some(1),
        tracks: Some(SourceTracks {
            video_pid: Some(256),
            audio: vec![SourceAudio {
                pid: 257,
                language: Some("eng".into()),
                channels: Some(2),
            }],
            ..SourceTracks::default()
        }),
        ..SourceFacts::default()
    }
}

#[derive(Debug)]
struct TestStream {
    bus: BusTx,
    facts: Option<SourceFacts>,
    psi: Vec<TsChunk>,
    primary: bool,
}

/// A [`SourceLookup`] with streams set up by hand.
#[derive(Debug, Default)]
pub struct TestSources {
    streams: Mutex<HashMap<String, TestStream>>,
    awake: Mutex<HashMap<String, usize>>,
}

impl TestSources {
    /// An empty lookup.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Adds (or replaces) stream `id` with `facts` and returns its bus.
    pub fn add(&self, id: &str, facts: Option<SourceFacts>) -> BusTx {
        let bus = BusTx::new(1024);
        lock(&self.streams).insert(
            id.to_owned(),
            TestStream {
                bus: bus.clone(),
                facts,
                psi: Vec::new(),
                primary: true,
            },
        );
        bus
    }

    /// Sets the facts of stream `id` (`None`: off air).
    pub fn set_facts(&self, id: &str, facts: Option<SourceFacts>) {
        if let Some(s) = lock(&self.streams).get_mut(id) {
            s.facts = facts;
        }
    }

    /// Sets the PAT/PMT snapshot of stream `id` and whether it is on its main input.
    pub fn set_psi(&self, id: &str, psi: Vec<TsChunk>, primary: bool) {
        if let Some(s) = lock(&self.streams).get_mut(id) {
            s.psi = psi;
            s.primary = primary;
        }
    }

    /// Removes stream `id`.
    pub fn remove(&self, id: &str) {
        lock(&self.streams).remove(id);
    }

    /// How often `keep_awake` was called for `id`.
    #[must_use]
    pub fn awake_calls(&self, id: &str) -> usize {
        lock(&self.awake).get(id).copied().unwrap_or(0)
    }
}

impl SourceLookup for TestSources {
    fn lookup(&self, id: &str) -> Option<SourceView> {
        lock(&self.streams).get(id).map(|s| SourceView {
            bus: s.bus.clone(),
            psi: s.psi.clone(),
            facts: s.facts.clone(),
            primary: s.primary,
        })
    }

    fn keep_awake(&self, id: &str) {
        *lock(&self.awake).entry(id.to_owned()).or_default() += 1;
    }
}

/// One chunk of seven TS packets (null packets with a counter in the payload).
#[must_use]
pub fn ts_chunk(counter: u8) -> TsChunk {
    let mut data = Vec::with_capacity(7 * 188);
    for i in 0..7_u8 {
        let mut p = [0xFF_u8; 188];
        p[0] = 0x47;
        p[1] = 0x1F;
        p[2] = 0xFF;
        p[3] = 0x10 | (i & 0x0F);
        p[4] = counter;
        data.extend_from_slice(&p);
    }
    TsChunk::new_unchecked(Bytes::from(data), Instant::now())
}

/// Publishes a chunk on `bus` every `every` until `cancel`.
pub fn pump(bus: BusTx, every: Duration, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        let mut n = 0_u8;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {
                    bus.send(ts_chunk(n));
                    n = n.wrapping_add(1);
                }
            }
        }
    })
}
