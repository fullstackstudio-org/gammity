//! The fallback of a stream that is transcoded inline while its worker is down (AD-75a).
//!
//! A rendition stream of an inline stream gets an internal `fallback` input after its
//! `transcode` input (the lowering adds it when the stream has a fallback: its lowest-priority
//! `image` or looping `file` input). The [`FallbackRenderer`] makes what that input plays: the
//! fallback encoded **once per rendition** with the command builder of the live worker, so the
//! loop has the rendition's codec, size, GOP, PIDs and bitrate, but without the worker: when
//! ffmpeg dies, the rendition stream fails over to the loop with its normal failover (Timeline
//! and CcFix keep the timeline and the continuity counters going) and comes back when the
//! worker delivers again.
//!
//! - **When.** The render needs the track layout of the live source (the PIDs and audio
//!   tracks the worker maps), so it runs in the background as soon as a worker of the
//!   transcoder has been built for the first time with a given layout. It never delays the
//!   worker or the stream. Renders run one at a time, in software, each in a process slot of
//!   `settings.transcoding.max_processes` taken only when one is free (a live worker never
//!   waits for a render; without a free slot a render tries again after [`SLOT_BACKOFF`]),
//!   and at the lowest CPU priority (nice 19).
//! - **What.** A picture given as `url` is fetched first like the 13.12 image input does it
//!   (PNG or JPEG only, at most [`MAX_PICTURE_BYTES`]) into a temporary file; a picture or clip
//!   given as `path` must be an absolute local path. ffmpeg reads and writes files only
//!   (`file:` URLs and `-protocol_whitelist file`), so a path is never taken for a protocol.
//! - **How.** Two ffmpeg runs: the source is first made into a short clip with the live
//!   source's layout (video on its PID and size, one silent audio track per audio track of the
//!   source, a whole number of GOPs and at least [`MIN_SECONDS`] long), then the clip goes
//!   through the command that the builder makes for this one rendition (input and output
//!   swapped for files).
//! - **Cache.** `<data_dir>/fallback/<hash>.ts`, the hash over the source (the content of a
//!   picture, the path, size and modification time of a clip), the rendition and transcoder
//!   settings and the layout: a change of any of them renders again. A loop that a current
//!   fallback uses is never removed; of the others the newest are kept, as many as there are
//!   fallbacks in the config and at least [`MAX_CACHED`]. A cached loop is checked to exist
//!   before it is used, and rendered again when it is gone.
//! - **Failure.** A render that fails leaves the rendition without a fallback: the stream goes
//!   down while the worker is down (the `transcoder_down` alert is raised as without a
//!   fallback), and the error is logged and shown in the rendition's status.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use gammity_config::model::{FallbackSource, Fps, Video};
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::command::{BuildRequest, OutputTarget, Pipeline, SourceFacts, SourceTracks};
use crate::probe::Capabilities;
use crate::profile::{Gop, ResolvedTranscoder};

/// A rendered loop is at least this long, in seconds (then rounded up to whole GOPs).
pub const MIN_SECONDS: f64 = 10.0;
/// Fewest loops kept in the cache directory that no current fallback uses (the limit grows
/// with the number of fallbacks in the config).
pub const MAX_CACHED: usize = 64;
/// Longest one ffmpeg run of a render may take.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(300);
/// Largest picture accepted from a file or URL (the limit of the image input, task 13.12).
pub const MAX_PICTURE_BYTES: usize = 16 * 1024 * 1024;
/// The nice value of a render: the lowest priority, so live workers win the CPU.
pub const RENDER_NICE: i32 = 19;
/// How long a render that found no free process slot waits before it looks again (it never
/// queues for one: live workers always win).
pub const SLOT_BACKOFF: Duration = Duration::from_secs(5);
/// The placeholder socket the builder is given; its URL is replaced by the output file.
const PLACEHOLDER: &str = "/gammity-fallback-render.sock";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs one ffmpeg command of a render. The real one starts a process; tests use a fake.
#[async_trait]
pub trait FallbackRunner: Send + Sync + fmt::Debug + 'static {
    /// Runs `program` with `args` to its end; the error is a message for people.
    async fn run(&self, program: &Path, args: &[String]) -> Result<(), String>;
}

/// Fetches a picture given as `url` (the image input's HTTP client in the binary).
#[async_trait]
pub trait PictureFetcher: Send + Sync + fmt::Debug + 'static {
    /// The body of `url`, at most [`MAX_PICTURE_BYTES`]; the error is a message for people
    /// that never contains the URL (it may carry credentials).
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String>;
}

/// A fetcher for a node without an HTTP client: every fetch fails.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoPictureFetcher;

#[async_trait]
impl PictureFetcher for NoPictureFetcher {
    async fn fetch(&self, _url: &str) -> Result<Vec<u8>, String> {
        Err("pictures cannot be fetched over HTTP on this node".into())
    }
}

/// The process slots a render must hold (`settings.transcoding.max_processes`).
pub trait RenderSlots: Send + Sync + fmt::Debug + 'static {
    /// A free slot, held until the returned guard is dropped; `None` while every slot is in
    /// use.
    fn try_acquire(&self) -> Option<Box<dyn Send>>;
}

/// Runs ffmpeg as a child process at [`RENDER_NICE`] (killed when the render is cancelled or
/// times out).
#[derive(Debug, Default)]
pub struct FfmpegRunner;

#[async_trait]
impl FallbackRunner for FfmpegRunner {
    async fn run(&self, program: &Path, args: &[String]) -> Result<(), String> {
        let child = tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", program.display()))?;
        if let Some(pid) = child
            .id()
            .and_then(|p| i32::try_from(p).ok())
            .and_then(rustix::process::Pid::from_raw)
            && let Err(e) = rustix::process::setpriority_process(Some(pid), RENDER_NICE)
        {
            tracing::debug!(error = %e, "cannot lower the priority of a fallback render");
        }
        let out = tokio::time::timeout(RUN_TIMEOUT, child.wait_with_output())
            .await
            .map_err(|_| format!("ffmpeg took longer than {}s", RUN_TIMEOUT.as_secs()))?
            .map_err(|e| format!("ffmpeg: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&out.stderr);
        let last: Vec<&str> = text
            .lines()
            .filter(|l| !l.contains('=') || l.contains(' '))
            .rev()
            .take(3)
            .collect();
        let detail = last.into_iter().rev().collect::<Vec<_>>().join(" | ");
        Err(format!("ffmpeg exited with {}: {detail}", out.status))
    }
}

/// The fallback of one rendition as the status shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FallbackStatus {
    /// `rendering`, `ready` or `failed`; `waiting` until a worker has run once (the layout of
    /// the source is not known before).
    pub state: &'static str,
    /// Why the last render failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
enum Render {
    Rendering { key: u64 },
    Ready { key: u64, path: PathBuf },
    Failed { key: u64, error: String },
}

impl Render {
    fn key(&self) -> u64 {
        match self {
            Self::Rendering { key } | Self::Ready { key, .. } | Self::Failed { key, .. } => *key,
        }
    }
}

type Id = (String, String);

#[derive(Debug, Default)]
struct State {
    /// `(transcoder, rendition)` -> what its fallback is made of.
    specs: HashMap<Id, FallbackSource>,
    renders: HashMap<Id, Render>,
    /// The latest plan asked for per fallback (a newer worker build supersedes an older one).
    pending: HashMap<Id, u64>,
    next_plan: u64,
}

impl State {
    /// The cache files the current fallbacks use (ready or being rendered).
    fn referenced(&self) -> HashSet<String> {
        self.renders
            .values()
            .filter(|r| !matches!(r, Render::Failed { .. }))
            .map(|r| file_name(r.key()))
            .collect()
    }
}

fn file_name(key: u64) -> String {
    format!("{key:016x}.ts")
}

/// Renders and caches the fallbacks; see the module documentation. Cheap to clone.
#[derive(Debug, Clone)]
pub struct FallbackRenderer {
    runner: Arc<dyn FallbackRunner>,
    fetcher: Arc<dyn PictureFetcher>,
    slots: Option<Arc<dyn RenderSlots>>,
    slot_backoff: Duration,
    state: Arc<Mutex<State>>,
    /// One render at a time.
    gate: Arc<Semaphore>,
    tracker: TaskTracker,
    cancel: CancellationToken,
}

/// What a render needs from the live worker.
#[derive(Debug, Clone)]
pub struct RenderContext<'a> {
    /// The transcoder as the worker runs it.
    pub transcoder: &'a ResolvedTranscoder,
    /// What this node's ffmpeg can do.
    pub capabilities: &'a Capabilities,
    /// The facts the worker was built with.
    pub facts: &'a SourceFacts,
    /// The ffmpeg executable.
    pub program: &'a Path,
    /// The data directory (the cache is `fallback/` in it).
    pub data_dir: &'a Path,
}

impl FallbackRenderer {
    /// A renderer whose ffmpeg runs go through `runner`, with tasks on `tracker`. Pictures given
    /// as `url` cannot be fetched and renders take no process slot until
    /// [`FallbackRenderer::with_fetcher`] and [`FallbackRenderer::with_slots`] say otherwise.
    #[must_use]
    pub fn new(
        runner: Arc<dyn FallbackRunner>,
        tracker: TaskTracker,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            runner,
            fetcher: Arc::new(NoPictureFetcher),
            slots: None,
            slot_backoff: SLOT_BACKOFF,
            state: Arc::new(Mutex::new(State::default())),
            gate: Arc::new(Semaphore::new(1)),
            tracker,
            cancel,
        }
    }

    /// Fetches pictures given as `url` with `fetcher`.
    #[must_use]
    pub fn with_fetcher(mut self, fetcher: Arc<dyn PictureFetcher>) -> Self {
        self.fetcher = fetcher;
        self
    }

    /// Runs every render in one of `slots`.
    #[must_use]
    pub fn with_slots(mut self, slots: Arc<dyn RenderSlots>) -> Self {
        self.slots = Some(slots);
        self
    }

    /// The fallbacks of the config: `(transcoder, rendition, source)` of every internal
    /// fallback input. Renders of fallbacks that are gone are forgotten.
    pub fn configure(&self, specs: Vec<(String, String, FallbackSource)>) {
        let mut state = lock(&self.state);
        state.specs = specs.into_iter().map(|(t, r, s)| ((t, r), s)).collect();
        let State {
            specs,
            renders,
            pending,
            ..
        } = &mut *state;
        renders.retain(|k, _| specs.contains_key(k));
        pending.retain(|k, _| specs.contains_key(k));
    }

    /// Whether transcoder `transcoder` has a fallback.
    #[must_use]
    pub fn has_fallback(&self, transcoder: &str) -> bool {
        lock(&self.state).specs.keys().any(|(t, _)| t == transcoder)
    }

    /// The rendered loop of the fallback of `rendition` of `transcoder`, when it is ready and
    /// its file is there (a loop removed from the cache is rendered again by the next worker
    /// build).
    #[must_use]
    pub fn file(&self, transcoder: &str, rendition: &str) -> Option<PathBuf> {
        let path = match lock(&self.state)
            .renders
            .get(&(transcoder.to_owned(), rendition.to_owned()))
        {
            Some(Render::Ready { path, .. }) => path.clone(),
            _ => return None,
        };
        // Outside the lock: a stat must not hold up the other users of the state.
        if path.is_file() {
            Some(path)
        } else {
            tracing::warn!(%transcoder, %rendition, path = %path.display(), "the rendered fallback is gone; it is rendered again with the next worker start");
            None
        }
    }

    /// The status of the fallback of `rendition` of `transcoder` (`None`: it has none).
    #[must_use]
    pub fn status(&self, transcoder: &str, rendition: &str) -> Option<FallbackStatus> {
        let state = lock(&self.state);
        let key = (transcoder.to_owned(), rendition.to_owned());
        if !state.specs.contains_key(&key) {
            return None;
        }
        Some(match state.renders.get(&key) {
            None if state.pending.contains_key(&key) => FallbackStatus {
                state: "rendering",
                error: None,
            },
            None => FallbackStatus {
                state: "waiting",
                error: None,
            },
            Some(Render::Rendering { .. }) => FallbackStatus {
                state: "rendering",
                error: None,
            },
            Some(Render::Ready { .. }) => FallbackStatus {
                state: "ready",
                error: None,
            },
            Some(Render::Failed { error, .. }) => FallbackStatus {
                state: "failed",
                error: Some(error.clone()),
            },
        })
    }

    /// A worker of `ctx.transcoder` was built: renders (in the background) every fallback of
    /// the transcoder whose loop is missing or stale. Never waits and touches no file: the
    /// source is looked at (and a picture fetched) by the background task.
    pub fn worker_built(&self, ctx: &RenderContext<'_>) {
        let t = ctx.transcoder;
        let plans: Vec<(String, FallbackSource, u64)> = {
            let mut state = lock(&self.state);
            let wanted: Vec<(String, FallbackSource)> = state
                .specs
                .iter()
                .filter(|((tid, _), _)| *tid == t.id)
                .map(|((_, r), s)| (r.clone(), s.clone()))
                .collect();
            wanted
                .into_iter()
                .map(|(rid, source)| {
                    state.next_plan += 1;
                    let plan = state.next_plan;
                    state.pending.insert((t.id.clone(), rid.clone()), plan);
                    (rid, source, plan)
                })
                .collect()
        };
        for (rendition, source, plan) in plans {
            let job = Job {
                transcoder: t.clone(),
                capabilities: ctx.capabilities.clone(),
                facts: ctx.facts.clone(),
                program: ctx.program.to_path_buf(),
                dir: ctx.data_dir.join("fallback"),
                rendition,
                source,
            };
            let this = self.clone();
            self.tracker.spawn(async move {
                tokio::select! {
                    () = this.cancel.cancelled() => {}
                    () = this.plan_and_render(job, plan) => {}
                }
            });
        }
    }

    /// Looks at the source, reuses a cached loop or renders one, and records the outcome.
    async fn plan_and_render(&self, job: Job, plan: u64) {
        let id = (job.transcoder.id.clone(), job.rendition.clone());
        let superseded = |state: &State, id: &Id| state.pending.get(id) != Some(&plan);
        let prepared = match prepare(&job.source, &job.dir, self.fetcher.as_ref()).await {
            Ok(p) => p,
            Err(error) => {
                let mut state = lock(&self.state);
                if !superseded(&state, &id) {
                    tracing::warn!(transcoder = %id.0, rendition = %id.1, "the fallback cannot be rendered: {error}");
                    state.pending.remove(&id);
                    state.renders.insert(id, Render::Failed { key: 0, error });
                }
                return;
            }
        };
        let key = render_key(&job, &prepared.fingerprint);
        let path = job.dir.join(file_name(key));
        let cached = {
            let path = path.clone();
            tokio::task::spawn_blocking(move || path.is_file())
                .await
                .unwrap_or(false)
        };
        {
            let mut state = lock(&self.state);
            if superseded(&state, &id) {
                return;
            }
            if cached {
                state.pending.remove(&id);
                state.renders.insert(id, Render::Ready { key, path });
                return;
            }
            if matches!(state.renders.get(&id), Some(Render::Rendering { key: k }) if *k == key) {
                // An earlier plan renders this very loop already.
                state.pending.remove(&id);
                return;
            }
            state.pending.remove(&id);
            state.renders.insert(id.clone(), Render::Rendering { key });
        }
        let Ok(_permit) = self.gate.acquire().await else {
            return;
        };
        let _slot = match &self.slots {
            Some(slots) => loop {
                if let Some(slot) = slots.try_acquire() {
                    break Some(slot);
                }
                tokio::time::sleep(self.slot_backoff).await;
            },
            None => None,
        };
        let result = job.render(self.runner.as_ref(), &prepared.input, key).await;
        drop(prepared);
        let (referenced, limit) = {
            let mut state = lock(&self.state);
            // A newer layout or config may have asked for another render meanwhile.
            if state.renders.get(&id).map(Render::key) == Some(key) {
                match result {
                    Ok(path) => {
                        tracing::info!(transcoder = %id.0, rendition = %id.1, path = %path.display(), "fallback rendered");
                        state.renders.insert(id, Render::Ready { key, path });
                    }
                    Err(error) => {
                        tracing::warn!(transcoder = %id.0, rendition = %id.1, "the fallback cannot be rendered: {error}");
                        state.renders.insert(id, Render::Failed { key, error });
                    }
                }
            }
            (state.referenced(), state.specs.len().max(MAX_CACHED))
        };
        let dir = job.dir.clone();
        let _ = tokio::task::spawn_blocking(move || trim_cache(&dir, &referenced, limit)).await;
    }
}

/// The source of a render as a local file, and what identifies its content.
#[derive(Debug)]
struct Prepared {
    /// The picture or clip ffmpeg reads.
    input: PathBuf,
    /// The content (a picture) or the identity (path, size, modification time of a clip).
    fingerprint: u64,
    /// A fetched picture, removed when the render is done.
    _temp: Option<TempFile>,
}

/// A temporary file that is removed when dropped.
#[derive(Debug)]
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether `data` starts like a PNG or a JPEG file.
fn is_png_or_jpeg(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1a\n") || data.starts_with(&[0xFF, 0xD8, 0xFF])
}

fn content_hash(data: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    h.finish()
}

/// A configured path, which must be absolute: a relative path would depend on the working
/// directory of the service.
fn local_path(path: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(path);
    if p.is_absolute() {
        Ok(p)
    } else {
        Err(format!(
            "the fallback path {path:?} is not an absolute path"
        ))
    }
}

/// Makes the source of a render a local file: fetches a picture given as `url` (into `dir`),
/// checks pictures to be PNG or JPEG of at most [`MAX_PICTURE_BYTES`], and fingerprints it.
/// File access runs off the async threads.
async fn prepare(
    source: &FallbackSource,
    dir: &Path,
    fetcher: &dyn PictureFetcher,
) -> Result<Prepared, String> {
    let check = |data: &[u8]| -> Result<(), String> {
        if data.len() > MAX_PICTURE_BYTES {
            return Err(format!(
                "the picture is larger than {MAX_PICTURE_BYTES} bytes"
            ));
        }
        if !is_png_or_jpeg(data) {
            return Err("the picture is not a PNG or JPEG file".into());
        }
        Ok(())
    };
    match source {
        FallbackSource::Image(i) => match (&i.path, &i.url) {
            (Some(path), _) => {
                let path = local_path(path)?;
                let read = path.clone();
                let data = tokio::task::spawn_blocking(move || read_capped(&read))
                    .await
                    .map_err(|e| format!("reading the picture: {e}"))??;
                check(&data)?;
                Ok(Prepared {
                    input: path,
                    fingerprint: content_hash(&data),
                    _temp: None,
                })
            }
            (None, Some(url)) => {
                let data = fetcher
                    .fetch(url)
                    .await
                    .map_err(|e| format!("fetching the picture: {e}"))?;
                check(&data)?;
                let fingerprint = content_hash(&data);
                let dir = dir.to_path_buf();
                let input = tokio::task::spawn_blocking(move || {
                    std::fs::create_dir_all(&dir)
                        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
                    let path = dir.join(format!("{fingerprint:016x}.picture"));
                    std::fs::write(&path, &data)
                        .map_err(|e| format!("cannot store the picture: {e}"))?;
                    Ok::<_, String>(path)
                })
                .await
                .map_err(|e| format!("storing the picture: {e}"))??;
                Ok(Prepared {
                    _temp: Some(TempFile(input.clone())),
                    input,
                    fingerprint,
                })
            }
            (None, None) => Err("the picture has neither path nor url".into()),
        },
        FallbackSource::File(f) => {
            let path = local_path(&f.path)?;
            let stat = path.clone();
            let meta = tokio::task::spawn_blocking(move || std::fs::metadata(&stat))
                .await
                .map_err(|e| format!("reading the clip: {e}"))?
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let mut h = std::collections::hash_map::DefaultHasher::new();
            path.hash(&mut h);
            meta.len().hash(&mut h);
            meta.modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .hash(&mut h);
            Ok(Prepared {
                input: path,
                fingerprint: h.finish(),
                _temp: None,
            })
        }
    }
}

/// The file at `path`, refused when it is larger than [`MAX_PICTURE_BYTES`].
fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut data = Vec::new();
    file.take(MAX_PICTURE_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(data)
}

/// The cache key of a render: the source (its settings and `fingerprint`), the rendition and
/// transcoder settings and the layout of the live source.
fn render_key(job: &Job, fingerprint: &u64) -> u64 {
    let t = &job.transcoder;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // `DefaultHasher::new` has fixed keys: the same inputs give the same file name on every run
    // of one build (a new build may render once more).
    format!("{:?}", job.source).hash(&mut h);
    fingerprint.hash(&mut h);
    job.rendition.hash(&mut h);
    format!("{:?}", t.renditions.iter().find(|r| r.id == job.rendition)).hash(&mut h);
    format!(
        "{:?}{:?}{:?}{:?}{:?}{:?}",
        t.gop, t.fps, t.audio, t.audio_tracks, t.deinterlace, t.crop
    )
    .hash(&mut h);
    format!("{:?}", layout(&job.facts)).hash(&mut h);
    h.finish()
}

/// The facts a render builds with: the live source's video and audio tracks (the clip has no
/// subtitle or data tracks).
fn layout(facts: &SourceFacts) -> SourceFacts {
    let mut f = facts.clone();
    f.capture = None;
    if let Some(tracks) = &mut f.tracks {
        *tracks = SourceTracks {
            video_pid: tracks.video_pid,
            audio: tracks.audio.clone(),
            ..SourceTracks::default()
        };
    }
    f
}

/// The length of a loop: at least [`MIN_SECONDS`], a whole number of GOPs.
fn loop_seconds(t: &ResolvedTranscoder, fps: Fps) -> f64 {
    let gop_s = match t.gop {
        Gop::Seconds(s) if s > 0.0 => s,
        Gop::Frames(n) if n > 0 && fps.num > 0 => {
            f64::from(n) * f64::from(fps.den) / f64::from(fps.num)
        }
        _ => 2.0,
    };
    (MIN_SECONDS / gop_s).ceil() * gop_s
}

/// A local file as an ffmpeg URL that no protocol can claim.
fn file_url(path: &Path) -> String {
    format!("file:{}", path.display())
}

#[derive(Debug)]
struct Job {
    transcoder: ResolvedTranscoder,
    capabilities: Capabilities,
    facts: SourceFacts,
    program: PathBuf,
    dir: PathBuf,
    rendition: String,
    source: FallbackSource,
}

impl Job {
    async fn render(
        &self,
        runner: &dyn FallbackRunner,
        input: &Path,
        key: u64,
    ) -> Result<PathBuf, String> {
        let mut t = self.transcoder.clone();
        t.renditions.retain(|r| r.id == self.rendition);
        match t.renditions.first().map(|r| &r.video) {
            None => return Err(format!("no rendition {:?}", self.rendition)),
            Some(Video::Copy(_)) => return Err("a copied video has no fallback".into()),
            Some(Video::Encode(_)) => {}
        }
        // Logos and burn-ins need the live worker's overlay planes.
        t.logo = None;
        t.burn.clear();
        let facts = layout(&self.facts);
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir))
            .await
            .map_err(|e| format!("cannot create the cache directory: {e}"))?
            .map_err(|e| format!("cannot create {}: {e}", self.dir.display()))?;
        let clip = self.dir.join(format!("{key:016x}.clip.ts"));
        let tmp = self.dir.join(format!("{key:016x}.part.ts"));
        let path = self.dir.join(file_name(key));
        let fps = facts.fps.or(t.fps).unwrap_or(Fps { num: 25, den: 1 });
        let seconds = loop_seconds(&t, fps);

        let result = async {
            runner
                .run(
                    &self.program,
                    &clip_args(&self.source, input, &facts, fps, seconds, &clip),
                )
                .await
                .map_err(|e| format!("preparing the fallback: {e}"))?;
            let cmd = crate::command::build(&BuildRequest {
                transcoder: &t,
                capabilities: &self.capabilities,
                source: &facts,
                outputs: &[OutputTarget {
                    rendition: self.rendition.clone(),
                    path: PLACEHOLDER.to_owned(),
                    service_name: None,
                    service_provider: None,
                }],
                pipeline: Pipeline::Software,
            })
            .map_err(|e| format!("cannot build the command: {e}"))?;
            let args = render_args(&cmd.args, &clip, &tmp)?;
            runner
                .run(&self.program, &args)
                .await
                .map_err(|e| format!("encoding the fallback: {e}"))?;
            let (from, to) = (tmp.clone(), path.clone());
            tokio::task::spawn_blocking(move || std::fs::rename(&from, &to))
                .await
                .map_err(|e| format!("cannot store {}: {e}", path.display()))?
                .map_err(|e| format!("cannot store {}: {e}", path.display()))?;
            Ok(path.clone())
        }
        .await;
        let (c, p) = (clip, tmp);
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_file(&c);
            let _ = std::fs::remove_file(&p);
        })
        .await;
        result
    }
}

/// The builder's arguments with the input (`pipe:0`) and the output (the placeholder socket)
/// swapped for `file:` URLs, the input restricted to the file protocol.
fn render_args(args: &[String], clip: &Path, out: &Path) -> Result<Vec<String>, String> {
    let url = format!("unix:{PLACEHOLDER}");
    let mut found = (false, false);
    let mut out_args = vec!["-y".to_owned()];
    for a in args {
        if a == "pipe:0" && !found.0 {
            found.0 = true;
            // `-protocol_whitelist` is an option of the input: it goes before its `-i`.
            let i = if out_args.last().is_some_and(|x| x == "-i") {
                out_args.len() - 1
            } else {
                out_args.len()
            };
            out_args.splice(i..i, ["-protocol_whitelist".to_owned(), "file".to_owned()]);
            out_args.push(file_url(clip));
        } else if *a == url {
            found.1 = true;
            out_args.push(file_url(out));
        } else {
            out_args.push(a.clone());
        }
    }
    if found == (true, true) {
        Ok(out_args)
    } else {
        Err("the command has an unexpected shape".into())
    }
}

/// The ffmpeg arguments that make the fallback source (the local file `input`) into a clip
/// with the live source's layout: H.264 video on the source's video PID and size, one silent
/// stereo AAC track per audio track of the source (with its PID and language), `seconds` long.
fn clip_args(
    source: &FallbackSource,
    input: &Path,
    facts: &SourceFacts,
    fps: Fps,
    seconds: f64,
    out: &Path,
) -> Vec<String> {
    let rate = format!("{}/{}", fps.num, fps.den.max(1));
    let duration = format!("{seconds:.3}");
    let (width, height) = match (facts.width, facts.height, source) {
        (Some(w), Some(h), _) => (w, h),
        (_, _, FallbackSource::Image(i)) => (i.width, i.height),
        _ => (1280, 720),
    };
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]
        .map(String::from)
        .to_vec();
    match source {
        FallbackSource::Image(_) => {
            a.extend(["-loop", "1", "-framerate"].map(String::from));
            a.push(rate.clone());
            a.extend(["-t".into(), duration.clone()]);
        }
        FallbackSource::File(_) => {
            a.extend([
                "-stream_loop".into(),
                "-1".into(),
                "-t".into(),
                duration.clone(),
            ]);
        }
    }
    a.extend(["-protocol_whitelist", "file", "-i"].map(String::from));
    a.push(file_url(input));
    let audio: Vec<_> = facts
        .tracks
        .as_ref()
        .map(|t| t.audio.clone())
        .unwrap_or_default();
    if !audio.is_empty() {
        a.extend(["-f", "lavfi", "-t"].map(String::from));
        a.push(duration.clone());
        a.extend(["-i", "anullsrc=r=48000:cl=stereo"].map(String::from));
    }
    a.extend(["-map", "0:v:0", "-vf"].map(String::from));
    a.push(format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease,\
         pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps={rate}"
    ));
    a.extend(
        [
            "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-g", "25",
        ]
        .map(String::from),
    );
    for (k, track) in audio.iter().enumerate() {
        a.extend(["-map".into(), "1:a:0".into()]);
        if let Some(lang) = &track.language {
            a.push(format!("-metadata:s:a:{k}"));
            a.push(format!("language={lang}"));
        }
    }
    if !audio.is_empty() {
        a.extend(["-c:a", "aac", "-b:a", "128k"].map(String::from));
    }
    let tracks = facts.tracks.as_ref();
    if let Some(pid) = tracks.and_then(|t| t.video_pid) {
        a.extend(["-streamid".into(), format!("0:{pid}")]);
    }
    for (k, track) in audio.iter().enumerate() {
        a.extend(["-streamid".into(), format!("{}:{}", k + 1, track.pid)]);
    }
    if let Some(pnr) = facts.pnr {
        a.extend(["-mpegts_service_id".into(), pnr.to_string()]);
    }
    a.extend(["-t".into(), duration, "-f".into(), "mpegts".into()]);
    a.push(file_url(out));
    a
}

/// Removes stray temporary files and, of the loops no current fallback uses (`referenced`
/// holds the file names in use), the oldest beyond `limit`. A loop in use is never removed.
fn trim_cache(dir: &Path, referenced: &HashSet<String>, limit: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut stale: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            p.extension().is_some_and(|x| x == "ts")
                && !name.ends_with(".part.ts")
                && !name.ends_with(".clip.ts")
                && !referenced.contains(&name)
        })
        .filter_map(|p| {
            std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .map(|t| (t, p))
        })
        .collect();
    if stale.len() <= limit {
        return;
    }
    stale.sort();
    for (_, p) in stale.iter().take(stale.len() - limit) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn the_command_reads_the_clip_and_writes_the_file() {
        let args: Vec<String> = ["-copyts", "-f", "mpegts", "-i", "pipe:0", "-c:v", "libx264"]
            .iter()
            .map(|s| (*s).to_owned())
            .chain([format!("unix:{PLACEHOLDER}")])
            .collect();
        let out = render_args(&args, Path::new("/c/clip.ts"), Path::new("/c/out.ts")).unwrap();
        assert_eq!(out[0], "-y");
        let text = out.join(" ");
        // Files only: no protocol other than `file` can be opened.
        assert!(
            text.contains("-protocol_whitelist file -i file:/c/clip.ts"),
            "{text}"
        );
        assert_eq!(out.last().unwrap(), "file:/c/out.ts");
        assert!(!out.iter().any(|a| a == "pipe:0" || a.starts_with("unix:")));
        assert!(render_args(&args[..5], Path::new("/a"), Path::new("/b")).is_err());
    }

    fn resolved(renditions: usize) -> ResolvedTranscoder {
        let list: Vec<String> = (0..renditions)
            .map(|k| {
                format!(
                    r#"{{ "id": "r{k}", "video": {{ "codec": "h264", "height": 360, "bitrate_kbps": 500 }} }}"#
                )
            })
            .collect();
        let config: gammity_config::Config = gammity_config::parse_str(&format!(
            r#"{{ "version": 1, "transcoders": [{{ "id": "t", "source": "s", "renditions": [{}] }}] }}"#,
            list.join(",")
        ))
        .unwrap();
        crate::profile::resolve(&config, &config.transcoders[0]).unwrap()
    }

    #[test]
    fn a_loop_is_a_whole_number_of_gops_and_at_least_ten_seconds() {
        let mut t = resolved(1);
        let fps = Fps { num: 25, den: 1 };
        t.gop = Gop::Seconds(2.0);
        assert!((loop_seconds(&t, fps) - 10.0).abs() < 1e-9);
        t.gop = Gop::Seconds(3.0);
        assert!((loop_seconds(&t, fps) - 12.0).abs() < 1e-9);
        t.gop = Gop::Frames(100);
        assert!((loop_seconds(&t, fps) - 12.0).abs() < 1e-9);
    }

    #[test]
    fn the_clip_has_the_layout_of_the_live_source() {
        let facts = SourceFacts {
            width: Some(1920),
            height: Some(1080),
            ..crate::testing::facts()
        };
        let image = FallbackSource::Image(
            serde_json::from_value(serde_json::json!({ "id": "s", "path": "/slate.png" })).unwrap(),
        );
        let a = clip_args(
            &image,
            Path::new("/slate.png"),
            &facts,
            Fps { num: 25, den: 1 },
            10.0,
            Path::new("/o.ts"),
        );
        let text = a.join(" ");
        assert!(text.contains("-loop 1"), "{text}");
        assert!(
            text.contains("-protocol_whitelist file -i file:/slate.png"),
            "{text}"
        );
        assert!(text.contains("scale=1920:1080"), "{text}");
        assert!(text.contains("-streamid 0:256"), "{text}");
        assert!(text.contains("-streamid 1:257"), "{text}");
        assert!(text.contains("language=eng"), "{text}");
        assert!(text.contains("-mpegts_service_id 1"), "{text}");
        assert_eq!(a.last().unwrap(), "file:/o.ts");
    }

    /// "Renders" by writing a few bytes to the output (the last argument) and counts runs.
    #[derive(Debug, Default)]
    struct WritingRunner {
        runs: AtomicUsize,
        inputs: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl FallbackRunner for WritingRunner {
        async fn run(&self, _program: &Path, args: &[String]) -> Result<(), String> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let input = args
                .iter()
                .position(|a| a == "-i")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_default();
            lock(&self.inputs).push(input);
            let out = args.last().unwrap();
            let out = out.strip_prefix("file:").unwrap_or(out);
            std::fs::write(out, b"ts").map_err(|e| e.to_string())
        }
    }

    #[derive(Debug, Default)]
    struct Pictures {
        fetched: Mutex<Vec<String>>,
        body: Mutex<Vec<u8>>,
    }

    #[async_trait]
    impl PictureFetcher for Pictures {
        async fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
            lock(&self.fetched).push(url.to_owned());
            Ok(lock(&self.body).clone())
        }
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really a picture";

    struct Rig {
        dir: PathBuf,
        renderer: FallbackRenderer,
        runner: Arc<WritingRunner>,
        pictures: Arc<Pictures>,
        tracker: TaskTracker,
    }

    impl Rig {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("gammity-fallback-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let runner = Arc::new(WritingRunner::default());
            let pictures = Arc::new(Pictures::default());
            *lock(&pictures.body) = PNG.to_vec();
            let tracker = TaskTracker::new();
            let renderer = FallbackRenderer::new(
                Arc::clone(&runner) as Arc<dyn FallbackRunner>,
                tracker.clone(),
                CancellationToken::new(),
            )
            .with_fetcher(Arc::clone(&pictures) as Arc<dyn PictureFetcher>);
            Self {
                dir,
                renderer,
                runner,
                pictures,
                tracker,
            }
        }

        fn picture(&self) -> PathBuf {
            let p = self.dir.join("slate.png");
            std::fs::write(&p, PNG).unwrap();
            p
        }

        async fn build(&self, t: &ResolvedTranscoder) {
            let caps = crate::testing::capabilities();
            let facts = crate::testing::facts();
            self.renderer.worker_built(&RenderContext {
                transcoder: t,
                capabilities: &caps,
                facts: &facts,
                program: Path::new("/usr/bin/ffmpeg"),
                data_dir: &self.dir,
            });
            self.settle(t).await;
        }

        /// Waits until no fallback of `t` is planned or rendering.
        async fn settle(&self, t: &ResolvedTranscoder) {
            for _ in 0..2000 {
                let busy = {
                    let state = lock(&self.renderer.state);
                    state.pending.keys().any(|(tid, _)| *tid == t.id)
                        || state.renders.iter().any(|((tid, _), r)| {
                            *tid == t.id && matches!(r, Render::Rendering { .. })
                        })
                };
                if !busy {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the renders do not finish");
        }

        fn loops(&self) -> usize {
            std::fs::read_dir(self.dir.join("fallback"))
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|x| x == "ts"))
                .count()
        }
    }

    fn image(path: &Path) -> FallbackSource {
        FallbackSource::Image(
            serde_json::from_value(
                serde_json::json!({ "id": "slate", "path": path.display().to_string() }),
            )
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn the_cache_keeps_every_loop_in_use_beyond_the_minimum() {
        let rig = Rig::new("many");
        let n = MAX_CACHED + 6;
        let t = resolved(n);
        let source = image(&rig.picture());
        rig.renderer.configure(
            t.renditions
                .iter()
                .map(|r| ("t".to_owned(), r.id.clone(), source.clone()))
                .collect(),
        );
        rig.build(&t).await;
        // One loop per rendition, every one ready and still on disk.
        assert_eq!(rig.loops(), n);
        for r in &t.renditions {
            assert_eq!(rig.renderer.status("t", &r.id).unwrap().state, "ready");
            assert!(rig.renderer.file("t", &r.id).is_some(), "{}", r.id);
        }
        // A worker built again renders nothing: the cache is used.
        let runs = rig.runner.runs.load(Ordering::SeqCst);
        rig.build(&t).await;
        assert_eq!(rig.runner.runs.load(Ordering::SeqCst), runs);
        rig.tracker.close();
    }

    #[tokio::test]
    async fn a_loop_that_is_gone_is_rendered_again() {
        let rig = Rig::new("gone");
        let t = resolved(1);
        rig.renderer
            .configure(vec![("t".into(), "r0".into(), image(&rig.picture()))]);
        rig.build(&t).await;
        let path = rig.renderer.file("t", "r0").unwrap();
        std::fs::remove_file(&path).unwrap();
        // Not handed out while it is missing, and the next worker build renders it again.
        assert!(rig.renderer.file("t", "r0").is_none());
        let runs = rig.runner.runs.load(Ordering::SeqCst);
        rig.build(&t).await;
        assert!(rig.runner.runs.load(Ordering::SeqCst) > runs);
        assert_eq!(rig.renderer.file("t", "r0"), Some(path));
    }

    #[tokio::test]
    async fn a_picture_url_is_fetched_and_keyed_on_its_content() {
        let rig = Rig::new("url");
        let t = resolved(1);
        let source = FallbackSource::Image(
            serde_json::from_value(
                serde_json::json!({ "id": "slate", "url": "https://slates.example/no-signal.png" }),
            )
            .unwrap(),
        );
        rig.renderer
            .configure(vec![("t".into(), "r0".into(), source)]);
        rig.build(&t).await;
        assert_eq!(rig.renderer.status("t", "r0").unwrap().state, "ready");
        assert_eq!(lock(&rig.pictures.fetched).len(), 1);
        // ffmpeg read the fetched picture from a local file, which is gone afterwards.
        let input = lock(&rig.runner.inputs)[0].clone();
        let local = input.strip_prefix("file:").unwrap();
        assert!(local.ends_with(".picture"), "{input}");
        assert!(!Path::new(local).exists());
        let first = rig.renderer.file("t", "r0").unwrap();
        // The same picture again: the cached loop is used.
        rig.build(&t).await;
        assert_eq!(rig.renderer.file("t", "r0").unwrap(), first);
        // Another picture behind the same URL: another loop.
        *lock(&rig.pictures.body) = b"\xFF\xD8\xFFanother picture".to_vec();
        rig.build(&t).await;
        assert_ne!(rig.renderer.file("t", "r0").unwrap(), first);
        // Not a picture: refused, with the reason in the status.
        *lock(&rig.pictures.body) = b"<html>".to_vec();
        rig.build(&t).await;
        let status = rig.renderer.status("t", "r0").unwrap();
        assert_eq!(status.state, "failed");
        assert!(status.error.unwrap().contains("PNG or JPEG"));
    }

    #[tokio::test]
    async fn a_relative_path_is_refused() {
        let rig = Rig::new("relative");
        let t = resolved(1);
        rig.renderer.configure(vec![(
            "t".into(),
            "r0".into(),
            image(Path::new("slates/slate.png")),
        )]);
        rig.build(&t).await;
        let status = rig.renderer.status("t", "r0").unwrap();
        assert_eq!(status.state, "failed");
        assert!(status.error.unwrap().contains("not an absolute path"));
        assert_eq!(rig.runner.runs.load(Ordering::SeqCst), 0);
    }

    /// Slots that are all taken until `free` is set.
    #[derive(Debug, Default)]
    struct Taken {
        free: std::sync::atomic::AtomicBool,
    }

    impl RenderSlots for Taken {
        fn try_acquire(&self) -> Option<Box<dyn Send>> {
            self.free
                .load(Ordering::SeqCst)
                .then(|| Box::new(()) as Box<dyn Send>)
        }
    }

    #[tokio::test]
    async fn a_render_waits_for_a_process_slot() {
        let mut rig = Rig::new("slots");
        let slots = Arc::new(Taken::default());
        rig.renderer = rig
            .renderer
            .clone()
            .with_slots(Arc::clone(&slots) as Arc<dyn RenderSlots>);
        rig.renderer.slot_backoff = Duration::from_millis(100);
        let t = resolved(1);
        rig.renderer
            .configure(vec![("t".into(), "r0".into(), image(&rig.picture()))]);
        let caps = crate::testing::capabilities();
        let facts = crate::testing::facts();
        rig.renderer.worker_built(&RenderContext {
            transcoder: &t,
            capabilities: &caps,
            facts: &facts,
            program: Path::new("/usr/bin/ffmpeg"),
            data_dir: &rig.dir,
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            rig.runner.runs.load(Ordering::SeqCst),
            0,
            "no slot, no ffmpeg"
        );
        assert_eq!(rig.renderer.status("t", "r0").unwrap().state, "rendering");
        slots.free.store(true, Ordering::SeqCst);
        rig.settle(&t).await;
        assert_eq!(rig.renderer.status("t", "r0").unwrap().state, "ready");
    }

    #[test]
    fn trimming_spares_the_loops_in_use() {
        let dir =
            std::env::temp_dir().join(format!("gammity-fallback-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for k in 0..10u64 {
            std::fs::write(dir.join(file_name(k)), b"ts").unwrap();
        }
        let referenced: HashSet<String> = (0..6u64).map(file_name).collect();
        trim_cache(&dir, &referenced, 2);
        let left: HashSet<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        for name in &referenced {
            assert!(left.contains(name), "{name} is in use");
        }
        assert_eq!(left.len(), 6 + 2, "{left:?}");
    }
}
