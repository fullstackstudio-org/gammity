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
//!   worker or the stream; renders run one at a time, in software.
//! - **How.** Two ffmpeg runs: the source is first made into a short clip with the live
//!   source's layout (video on its PID and size, one silent audio track per audio track of the
//!   source, a whole number of GOPs and at least [`MIN_SECONDS`] long), then the clip goes
//!   through the command that the builder makes for this one rendition (input and output
//!   swapped for files).
//! - **Cache.** `<data_dir>/fallback/<hash>.ts`, the hash over the source file (path, size,
//!   modification time), the rendition and transcoder settings and the layout: a change of any
//!   of them renders again. At most [`MAX_CACHED`] files are kept (the oldest go).
//! - **Failure.** A render that fails leaves the rendition without a fallback: the stream goes
//!   down while the worker is down (the `transcoder_down` alert is raised as without a
//!   fallback), and the error is logged and shown in the rendition's status.

use std::collections::HashMap;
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
/// Most rendered loops kept in the cache directory.
pub const MAX_CACHED: usize = 64;
/// Longest one ffmpeg run of a render may take.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(300);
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

/// Runs ffmpeg as a child process (killed when the render is cancelled or times out).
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

#[derive(Debug, Default)]
struct State {
    /// `(transcoder, rendition)` -> what its fallback is made of.
    specs: HashMap<(String, String), FallbackSource>,
    renders: HashMap<(String, String), Render>,
}

/// Renders and caches the fallbacks; see the module documentation. Cheap to clone.
#[derive(Debug, Clone)]
pub struct FallbackRenderer {
    runner: Arc<dyn FallbackRunner>,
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
    /// A renderer whose ffmpeg runs go through `runner`, with tasks on `tracker`.
    #[must_use]
    pub fn new(
        runner: Arc<dyn FallbackRunner>,
        tracker: TaskTracker,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            runner,
            state: Arc::new(Mutex::new(State::default())),
            gate: Arc::new(Semaphore::new(1)),
            tracker,
            cancel,
        }
    }

    /// The fallbacks of the config: `(transcoder, rendition, source)` of every internal
    /// fallback input. Renders of fallbacks that are gone are forgotten.
    pub fn configure(&self, specs: Vec<(String, String, FallbackSource)>) {
        let mut state = lock(&self.state);
        state.specs = specs.into_iter().map(|(t, r, s)| ((t, r), s)).collect();
        let State { specs, renders } = &mut *state;
        renders.retain(|k, _| specs.contains_key(k));
    }

    /// Whether transcoder `transcoder` has a fallback.
    #[must_use]
    pub fn has_fallback(&self, transcoder: &str) -> bool {
        lock(&self.state).specs.keys().any(|(t, _)| t == transcoder)
    }

    /// The rendered loop of the fallback of `rendition` of `transcoder`, when it is ready.
    #[must_use]
    pub fn file(&self, transcoder: &str, rendition: &str) -> Option<PathBuf> {
        match lock(&self.state)
            .renders
            .get(&(transcoder.to_owned(), rendition.to_owned()))
        {
            Some(Render::Ready { path, .. }) => Some(path.clone()),
            _ => None,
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
    /// the transcoder whose loop is missing or stale. Never waits.
    pub fn worker_built(&self, ctx: &RenderContext<'_>) {
        let t = ctx.transcoder;
        let dir = ctx.data_dir.join("fallback");
        let jobs: Vec<(String, FallbackSource, u64)> = {
            let mut state = lock(&self.state);
            let wanted: Vec<(String, FallbackSource)> = state
                .specs
                .iter()
                .filter(|((tid, _), _)| *tid == t.id)
                .map(|((_, r), s)| (r.clone(), s.clone()))
                .collect();
            let mut jobs = Vec::new();
            for (rid, source) in wanted {
                let key = render_key(t, &rid, &source, ctx.facts);
                let id = (t.id.clone(), rid.clone());
                if state.renders.get(&id).is_some_and(|r| r.key() == key) {
                    continue;
                }
                let path = dir.join(format!("{key:016x}.ts"));
                if path.is_file() {
                    state.renders.insert(id, Render::Ready { key, path });
                    continue;
                }
                state.renders.insert(id, Render::Rendering { key });
                jobs.push((rid, source, key));
            }
            jobs
        };
        for (rid, source, key) in jobs {
            let job = Job {
                transcoder: t.clone(),
                capabilities: ctx.capabilities.clone(),
                facts: ctx.facts.clone(),
                program: ctx.program.to_path_buf(),
                dir: dir.clone(),
                rendition: rid,
                source,
                key,
            };
            let this = self.clone();
            self.tracker.spawn(async move {
                let Ok(_permit) = this.gate.acquire().await else {
                    return;
                };
                let id = (job.transcoder.id.clone(), job.rendition.clone());
                let result = tokio::select! {
                    () = this.cancel.cancelled() => return,
                    r = job.render(this.runner.as_ref()) => r,
                };
                let mut state = lock(&this.state);
                // A newer layout or config may have asked for another render meanwhile.
                if state.renders.get(&id).map(Render::key) != Some(job.key) {
                    return;
                }
                match result {
                    Ok(path) => {
                        tracing::info!(transcoder = %id.0, rendition = %id.1, path = %path.display(), "fallback rendered");
                        state.renders.insert(id, Render::Ready { key: job.key, path });
                    }
                    Err(error) => {
                        tracing::warn!(transcoder = %id.0, rendition = %id.1, "the fallback cannot be rendered: {error}");
                        state.renders.insert(
                            id,
                            Render::Failed {
                                key: job.key,
                                error,
                            },
                        );
                    }
                }
            });
        }
    }
}

/// The cache key of a render: the source file, the rendition and transcoder settings and the
/// layout of the live source.
fn render_key(
    t: &ResolvedTranscoder,
    rendition: &str,
    source: &FallbackSource,
    facts: &SourceFacts,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // `DefaultHasher::new` has fixed keys: the same inputs give the same file name on every run
    // of one build (a new build may render once more).
    format!("{source:?}").hash(&mut h);
    if let Ok(meta) = std::fs::metadata(source_path(source)) {
        meta.len().hash(&mut h);
        meta.modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .hash(&mut h);
    }
    rendition.hash(&mut h);
    format!("{:?}", t.renditions.iter().find(|r| r.id == rendition)).hash(&mut h);
    format!(
        "{:?}{:?}{:?}{:?}{:?}{:?}",
        t.gop, t.fps, t.audio, t.audio_tracks, t.deinterlace, t.crop
    )
    .hash(&mut h);
    format!("{:?}", layout(facts)).hash(&mut h);
    h.finish()
}

fn source_path(source: &FallbackSource) -> PathBuf {
    match source {
        FallbackSource::Image(i) => PathBuf::from(i.path.clone().unwrap_or_default()),
        FallbackSource::File(f) => PathBuf::from(&f.path),
    }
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

#[derive(Debug)]
struct Job {
    transcoder: ResolvedTranscoder,
    capabilities: Capabilities,
    facts: SourceFacts,
    program: PathBuf,
    dir: PathBuf,
    rendition: String,
    source: FallbackSource,
    key: u64,
}

impl Job {
    async fn render(&self, runner: &dyn FallbackRunner) -> Result<PathBuf, String> {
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
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("cannot create {}: {e}", self.dir.display()))?;
        let clip = self.dir.join(format!("{:016x}.clip.ts", self.key));
        let tmp = self.dir.join(format!("{:016x}.part.ts", self.key));
        let path = self.dir.join(format!("{:016x}.ts", self.key));
        let fps = facts.fps.or(t.fps).unwrap_or(Fps { num: 25, den: 1 });
        let seconds = loop_seconds(&t, fps);

        let result = async {
            runner
                .run(
                    &self.program,
                    &clip_args(&self.source, &facts, fps, seconds, &clip),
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
            std::fs::rename(&tmp, &path)
                .map_err(|e| format!("cannot store {}: {e}", path.display()))?;
            Ok(path.clone())
        }
        .await;
        let _ = std::fs::remove_file(&clip);
        let _ = std::fs::remove_file(&tmp);
        trim_cache(&self.dir);
        result
    }
}

/// The builder's arguments with the input (`pipe:0`) and the output (the placeholder socket)
/// swapped for files.
fn render_args(args: &[String], clip: &Path, out: &Path) -> Result<Vec<String>, String> {
    let url = format!("unix:{PLACEHOLDER}");
    let mut found = (false, false);
    let mut out_args = vec!["-y".to_owned()];
    for a in args {
        if a == "pipe:0" && !found.0 {
            found.0 = true;
            out_args.push(clip.display().to_string());
        } else if *a == url {
            found.1 = true;
            out_args.push(out.display().to_string());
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

/// The ffmpeg arguments that make the fallback source into a clip with the live source's
/// layout: H.264 video on the source's video PID and size, one silent stereo AAC track per
/// audio track of the source (with its PID and language), `seconds` long.
fn clip_args(
    source: &FallbackSource,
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
        FallbackSource::Image(i) => {
            a.extend(["-loop", "1", "-framerate"].map(String::from));
            a.push(rate.clone());
            a.extend(["-t".into(), duration.clone(), "-i".into()]);
            a.push(i.path.clone().unwrap_or_default());
        }
        FallbackSource::File(f) => {
            a.extend([
                "-stream_loop".into(),
                "-1".into(),
                "-t".into(),
                duration.clone(),
                "-i".into(),
            ]);
            a.push(f.path.clone());
        }
    }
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
    a.push(out.display().to_string());
    a
}

/// Removes the oldest loops beyond [`MAX_CACHED`] (and stray temporary files).
fn trim_cache(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut loops: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "ts")
                && !p.to_string_lossy().ends_with(".part.ts")
                && !p.to_string_lossy().ends_with(".clip.ts")
        })
        .filter_map(|p| {
            std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .map(|t| (t, p))
        })
        .collect();
    if loops.len() <= MAX_CACHED {
        return;
    }
    loops.sort();
    for (_, p) in loops.iter().take(loops.len() - MAX_CACHED) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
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
        assert!(out.contains(&"/c/clip.ts".to_owned()));
        assert_eq!(out.last().unwrap(), "/c/out.ts");
        assert!(!out.iter().any(|a| a == "pipe:0" || a.starts_with("unix:")));
        assert!(render_args(&args[..5], Path::new("/a"), Path::new("/b")).is_err());
    }

    #[test]
    fn a_loop_is_a_whole_number_of_gops_and_at_least_ten_seconds() {
        let config: gammity_config::Config = gammity_config::parse_str(
            r#"{ "version": 1, "transcoders": [{ "id": "t", "source": "s", "renditions": [
                { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } }
            ] }] }"#,
        )
        .unwrap();
        let mut t = crate::profile::resolve(&config, &config.transcoders[0]).unwrap();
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
            &facts,
            Fps { num: 25, den: 1 },
            10.0,
            Path::new("/o.ts"),
        );
        let text = a.join(" ");
        assert!(text.contains("-loop 1"), "{text}");
        assert!(text.contains("scale=1920:1080"), "{text}");
        assert!(text.contains("-streamid 0:256"), "{text}");
        assert!(text.contains("-streamid 1:257"), "{text}");
        assert!(text.contains("language=eng"), "{text}");
        assert!(text.contains("-mpegts_service_id 1"), "{text}");
        assert_eq!(a.last().unwrap(), "/o.ts");
    }
}
