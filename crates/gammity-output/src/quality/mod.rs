//! Picture and audio quality monitoring: black picture, frozen picture, silence and loudness
//! (EBU R128) per stream, with `ffmpeg` as an optional external process.
//!
//! One monitor task runs per monitored stream (see [`QualityRegistry::apply`]). It subscribes
//! to the stream bus like an output, follows the PAT/PMT itself and picks the tracks
//! (`video_pid` or the first video; `audio_pids`, `audio_languages` or every audio track).
//! Depending on the modes it runs:
//!
//! - `video: keyframes`: a [`KeyframeGrabber`](gammity_segment::KeyframeGrabber) keeps the
//!   latest keyframe; every `keyframe_interval_s` a short ffmpeg run decodes it into a 64x36
//!   grey picture, which [`tracker`] checks for black (98 % of the pixels below the luma
//!   threshold) and compares with the previous one (frozen).
//! - `video: full` and `audio: silence | loudness`: one long-running ffmpeg per stream, fed
//!   through its stdin with the PAT/PMT and the selected PIDs only, running `blackdetect`,
//!   `freezedetect`, `silencedetect` and `ebur128`; its log is parsed by [`parse`].
//!
//! The feed never slows the stream down: the monitor reads the bus like any subscriber (a
//! slow monitor misses chunks, the stream does not wait) and hands chunks to the writer over
//! a bounded queue; when ffmpeg does not keep up the monitor drops chunks
//! ([`QualitySnapshot::dropped_chunks`]). ffmpeg restarts with a backoff when it exits and is
//! killed when the stream stops, the monitor is reconfigured, or the stream sends no data for
//! a few seconds. Without ffmpeg the monitor reports `unavailable` and nothing else changes.
//!
//! State changes become [`StreamEvent`](gammity_core::StreamEvent)s on the process event bus
//! (WebSocket `stream.event`, webhooks), a log line, an entry in the incident history and
//! counters for the metrics.

mod monitor;
pub mod parse;
pub mod tracker;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::model::{AudioCheck, EffectiveQuality, VideoCheck};
use gammity_core::{StreamEvent, StreamEventKind, StreamEvents, StreamId, SupervisorView};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use parse::{FfEvent, parse_line};
pub use tracker::{LoudnessState, QualityLevel, Thresholds, Tracker, Transition};

use crate::preview::detect_ffmpeg;

/// Incidents kept per stream.
pub const INCIDENT_HISTORY: usize = 50;

/// The kind of an incident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IncidentKind {
    /// Black picture.
    Black,
    /// Frozen picture.
    Freeze,
    /// Silence on an audio track.
    Silence,
    /// Loudness out of range on an audio track.
    Loudness,
}

impl IncidentKind {
    /// Every kind, in metric order.
    pub const ALL: [Self; 4] = [Self::Black, Self::Freeze, Self::Silence, Self::Loudness];

    /// Stable lowercase name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Black => "black",
            Self::Freeze => "freeze",
            Self::Silence => "silence",
            Self::Loudness => "loudness",
        }
    }

    fn of(kind: StreamEventKind) -> Option<(Self, bool)> {
        Some(match kind {
            StreamEventKind::BlackStart => (Self::Black, true),
            StreamEventKind::BlackEnd => (Self::Black, false),
            StreamEventKind::FreezeStart => (Self::Freeze, true),
            StreamEventKind::FreezeEnd => (Self::Freeze, false),
            StreamEventKind::SilenceStart => (Self::Silence, true),
            StreamEventKind::SilenceEnd => (Self::Silence, false),
            StreamEventKind::LoudnessOutOfRange => (Self::Loudness, true),
            StreamEventKind::LoudnessInRange => (Self::Loudness, false),
            _ => return None,
        })
    }

    fn index(self) -> usize {
        match self {
            Self::Black => 0,
            Self::Freeze => 1,
            Self::Silence => 2,
            Self::Loudness => 3,
        }
    }
}

/// One incident of the history.
#[derive(Debug, Clone, PartialEq)]
pub struct Incident {
    /// What.
    pub kind: IncidentKind,
    /// The audio PID, for audio incidents.
    pub pid: Option<u16>,
    /// For loudness: loud or quiet.
    pub loudness: Option<LoudnessState>,
    /// Began, Unix ms.
    pub started_ms: u64,
    /// Ended, Unix ms (`None` while it lasts).
    pub ended_ms: Option<u64>,
    /// The reason of the start event.
    pub detail: String,
}

/// One audio track in a [`QualitySnapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct TrackSnapshot {
    /// PID.
    pub pid: u16,
    /// ISO 639 language from the PMT.
    pub language: Option<String>,
    /// Codec.
    pub codec: String,
    /// Silent since, Unix ms.
    pub silent_since_ms: Option<u64>,
    /// Momentary loudness, LUFS (`None` without a measurement).
    pub momentary_lufs: Option<f64>,
    /// Short-term loudness, LUFS.
    pub short_term_lufs: Option<f64>,
    /// Integrated loudness since the monitor started, LUFS.
    pub integrated_lufs: Option<f64>,
    /// Highest true peak since the monitor started, dBTP.
    pub true_peak_dbtp: Option<f64>,
    /// Loudness state.
    pub loudness: LoudnessState,
    /// Out of range since, Unix ms.
    pub loudness_since_ms: Option<u64>,
    /// Short-term loudness once per second, `(Unix ms, LUFS)`.
    pub history: Vec<(u64, Option<f32>)>,
}

/// The quality state of one stream.
#[derive(Debug, Clone, PartialEq)]
pub struct QualitySnapshot {
    /// Overall state.
    pub level: QualityLevel,
    /// Why monitoring is unavailable or limited, for people.
    pub reason: Option<String>,
    /// How the picture is checked.
    pub video: VideoCheck,
    /// How the audio is checked.
    pub audio: AudioCheck,
    /// The video PID being checked.
    pub video_pid: Option<u16>,
    /// Black since, Unix ms.
    pub black_since_ms: Option<u64>,
    /// Frozen since, Unix ms.
    pub frozen_since_ms: Option<u64>,
    /// Silent since (earliest silent track), Unix ms.
    pub silent_since_ms: Option<u64>,
    /// Loudness out of range since (earliest track), Unix ms.
    pub loudness_since_ms: Option<u64>,
    /// Audio tracks.
    pub tracks: Vec<TrackSnapshot>,
    /// Incidents, newest first.
    pub incidents: Vec<Incident>,
    /// Incidents since the monitor was first started, per kind ([`IncidentKind::ALL`] order).
    pub incident_counts: [u64; 4],
    /// Chunks the monitor dropped because ffmpeg did not keep up (the stream is unaffected).
    pub dropped_chunks: u64,
    /// Times ffmpeg was restarted after it exited.
    pub restarts: u64,
    /// Target loudness, LUFS.
    pub target_lufs: f64,
    /// Allowed distance from the target, LU.
    pub tolerance_lu: f64,
}

impl QualitySnapshot {
    /// Incidents of `kind` so far.
    #[must_use]
    pub fn count(&self, kind: IncidentKind) -> u64 {
        self.incident_counts[kind.index()]
    }
}

#[derive(Debug)]
struct HandleState {
    video: VideoCheck,
    audio: AudioCheck,
    video_pid: Option<u16>,
    tracker: Tracker,
    unavailable: Option<String>,
    incidents: VecDeque<Incident>,
    counts: [u64; 4],
    dropped_chunks: u64,
    restarts: u64,
}

/// Live quality state of one stream; survives reconfigurations of its monitor.
#[derive(Debug)]
pub struct QualityHandle {
    stream: StreamId,
    events: StreamEvents,
    state: Mutex<HandleState>,
}

/// Unix milliseconds now.
#[must_use]
pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The thresholds of the tracker for `q`.
#[must_use]
pub fn thresholds(q: &EffectiveQuality) -> Thresholds {
    let ms = |s: f64| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let v = (s.max(0.0) * 1000.0).round() as u64;
        v
    };
    Thresholds {
        black_threshold: q.black_threshold,
        black_min_ms: ms(q.black_min_duration_s),
        freeze_min_ms: ms(q.freeze_min_duration_s),
        silence_min_ms: ms(q.silence_min_duration_s),
        loudness: q.audio == AudioCheck::Loudness,
        target_lufs: q.loudness_target_lufs,
        tolerance_lu: q.loudness_tolerance_lu,
        loudness_min_ms: ms(q.loudness_min_duration_s),
    }
}

impl QualityHandle {
    /// A handle for stream `stream` with settings `q`; transitions go to `events`.
    #[must_use]
    pub fn new(stream: StreamId, q: &EffectiveQuality, events: StreamEvents) -> Self {
        Self {
            stream,
            events,
            state: Mutex::new(HandleState {
                video: q.video,
                audio: q.audio,
                video_pid: None,
                tracker: Tracker::new(thresholds(q)),
                unavailable: Some("waiting for the stream".to_owned()),
                incidents: VecDeque::new(),
                counts: [0; 4],
                dropped_chunks: 0,
                restarts: 0,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HandleState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The stream.
    #[must_use]
    pub fn stream(&self) -> &StreamId {
        &self.stream
    }

    /// Takes new settings: open conditions end (the monitor restarts), the history stays.
    fn reconfigure(&self, q: &EffectiveQuality) {
        self.update(|t| t.interrupt(unix_ms(), "monitoring was reconfigured"));
        let mut s = self.lock();
        s.video = q.video;
        s.audio = q.audio;
        let tracks = s
            .tracker
            .tracks()
            .iter()
            .map(|t| (t.pid, t.language.clone(), t.codec.clone()))
            .collect();
        s.tracker = Tracker::new(thresholds(q));
        s.tracker.set_tracks(tracks);
    }

    /// Runs `f` on the tracker and publishes the transitions it returns.
    pub fn update(&self, f: impl FnOnce(&mut Tracker) -> Vec<Transition>) {
        let transitions = {
            let mut s = self.lock();
            let transitions = f(&mut s.tracker);
            for t in &transitions {
                record(&mut s, t);
            }
            transitions
        };
        let at_ms = unix_ms();
        for t in transitions {
            let started = matches!(
                t.kind,
                StreamEventKind::BlackStart
                    | StreamEventKind::FreezeStart
                    | StreamEventKind::SilenceStart
                    | StreamEventKind::LoudnessOutOfRange
            );
            if started {
                tracing::warn!(stream = %self.stream, event = t.kind.as_str(), "{}", t.reason);
            } else {
                tracing::info!(stream = %self.stream, event = t.kind.as_str(), "{}", t.reason);
            }
            self.events.send(StreamEvent {
                stream: self.stream.clone(),
                kind: t.kind,
                input: None,
                from: None,
                reason: t.reason,
                at_ms,
                switch: None,
            });
        }
    }

    /// Marks monitoring as unavailable (`Some(reason)`) or working (`None`).
    pub fn set_unavailable(&self, reason: Option<String>) {
        let mut s = self.lock();
        if s.unavailable != reason {
            match &reason {
                Some(r) => {
                    tracing::info!(stream = %self.stream, "quality monitoring unavailable: {r}")
                }
                None => tracing::info!(stream = %self.stream, "quality monitoring running"),
            }
            s.unavailable = reason;
        }
    }

    /// Whether monitoring is marked unavailable.
    #[must_use]
    pub fn is_unavailable(&self) -> bool {
        self.lock().unavailable.is_some()
    }

    fn set_video_pid(&self, pid: Option<u16>) {
        self.lock().video_pid = pid;
    }

    fn add_dropped(&self, n: u64) {
        self.lock().dropped_chunks += n;
    }

    fn add_restart(&self) {
        self.lock().restarts += 1;
    }

    /// The current state.
    #[must_use]
    pub fn snapshot(&self) -> QualitySnapshot {
        let s = self.lock();
        let t = &s.tracker;
        QualitySnapshot {
            level: if s.unavailable.is_some() {
                QualityLevel::Unavailable
            } else {
                t.level()
            },
            reason: s.unavailable.clone(),
            video: s.video,
            audio: s.audio,
            video_pid: s.video_pid,
            black_since_ms: t.black_since(),
            frozen_since_ms: t.frozen_since(),
            silent_since_ms: t.silent_since(),
            loudness_since_ms: t.loudness().map(|(_, since)| since),
            tracks: t
                .tracks()
                .iter()
                .map(|tr| {
                    let v = tr.values;
                    let finite = |x: f64| (x.is_finite() && x > -70.0).then_some(x);
                    TrackSnapshot {
                        pid: tr.pid,
                        language: tr.language.clone(),
                        codec: tr.codec.clone(),
                        silent_since_ms: tr.silent,
                        momentary_lufs: v.and_then(|v| finite(v.momentary)),
                        short_term_lufs: v.and_then(|v| finite(v.short_term)),
                        integrated_lufs: v.and_then(|v| finite(v.integrated)),
                        true_peak_dbtp: v.and_then(|v| v.true_peak).filter(|p| p.is_finite()),
                        loudness: tr.state,
                        loudness_since_ms: tr.state_since,
                        history: tr.history.iter().copied().collect(),
                    }
                })
                .collect(),
            incidents: s.incidents.iter().rev().cloned().collect(),
            incident_counts: s.counts,
            dropped_chunks: s.dropped_chunks,
            restarts: s.restarts,
            target_lufs: t.thresholds().target_lufs,
            tolerance_lu: t.thresholds().tolerance_lu,
        }
    }
}

fn record(s: &mut HandleState, t: &Transition) {
    let Some((kind, start)) = IncidentKind::of(t.kind) else {
        return;
    };
    if start {
        s.counts[kind.index()] += 1;
        s.incidents.push_back(Incident {
            kind,
            pid: t.pid,
            loudness: t.loudness,
            started_ms: t.since_ms,
            ended_ms: None,
            detail: t.reason.clone(),
        });
        while s.incidents.len() > INCIDENT_HISTORY {
            s.incidents.pop_front();
        }
    } else if let Some(i) = s
        .incidents
        .iter_mut()
        .rev()
        .find(|i| i.kind == kind && i.pid == t.pid && i.ended_ms.is_none())
    {
        i.ended_ms = Some(t.since_ms);
    }
}

#[derive(Debug)]
struct Running {
    quality: EffectiveQuality,
    ffmpeg: Option<PathBuf>,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

#[derive(Debug, Default)]
struct RegInner {
    handles: RwLock<HashMap<StreamId, Arc<QualityHandle>>>,
    running: Mutex<HashMap<StreamId, Running>>,
    /// The `ffmpeg_path` setting and what was found for it.
    ffmpeg: Mutex<Option<(Option<String>, Option<PathBuf>)>>,
}

/// The quality monitors of every stream and their state. Cheap to clone; clones share
/// state.
#[derive(Debug, Clone, Default)]
pub struct QualityRegistry {
    inner: Arc<RegInner>,
}

impl QualityRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn ffmpeg(&self, configured: Option<&str>) -> Option<PathBuf> {
        let mut f = self
            .inner
            .ffmpeg
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let want = configured.map(str::to_owned);
        match &*f {
            Some((c, p)) if *c == want => p.clone(),
            _ => {
                let p = detect_ffmpeg(configured);
                *f = Some((want, p.clone()));
                p
            }
        }
    }

    /// Runs a monitor for every stream in `wanted` and stops the others. A monitor whose
    /// settings (and ffmpeg) did not change keeps running; a changed one restarts. Needs a
    /// Tokio runtime.
    pub fn apply(
        &self,
        ffmpeg_path: Option<&str>,
        wanted: Vec<(StreamId, EffectiveQuality)>,
        view: &SupervisorView,
        events: &StreamEvents,
    ) {
        let ffmpeg = self.ffmpeg(ffmpeg_path);
        let mut running = self
            .inner
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut handles = self
            .inner
            .handles
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        running.retain(|id, r| {
            let keep = wanted.iter().any(|(w, _)| w == id);
            if !keep {
                r.cancel.cancel();
            }
            keep
        });
        handles.retain(|id, _| wanted.iter().any(|(w, _)| w == id));
        for (id, q) in wanted {
            if let Some(r) = running.get(&id)
                && r.quality == q
                && r.ffmpeg == ffmpeg
                && !r.task.is_finished()
            {
                continue;
            }
            if let Some(old) = running.remove(&id) {
                old.cancel.cancel();
            }
            let handle = match handles.get(&id) {
                Some(h) => {
                    h.reconfigure(&q);
                    Arc::clone(h)
                }
                None => {
                    let h = Arc::new(QualityHandle::new(id.clone(), &q, events.clone()));
                    handles.insert(id.clone(), Arc::clone(&h));
                    h
                }
            };
            let cancel = CancellationToken::new();
            let task = tokio::spawn(
                monitor::Monitor {
                    stream: id.clone(),
                    quality: q.clone(),
                    ffmpeg: ffmpeg.clone(),
                    view: view.clone(),
                    handle,
                    cancel: cancel.clone(),
                }
                .run(),
            );
            running.insert(
                id,
                Running {
                    quality: q,
                    ffmpeg: ffmpeg.clone(),
                    cancel,
                    task,
                },
            );
        }
    }

    /// The state handle of stream `id`, when it is monitored.
    #[must_use]
    pub fn get(&self, id: &StreamId) -> Option<Arc<QualityHandle>> {
        self.inner
            .handles
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// The current state of stream `id`, when it is monitored.
    #[must_use]
    pub fn snapshot(&self, id: &StreamId) -> Option<QualitySnapshot> {
        self.get(id).map(|h| h.snapshot())
    }

    /// Every monitored stream.
    #[must_use]
    pub fn all(&self) -> Vec<(StreamId, Arc<QualityHandle>)> {
        self.inner
            .handles
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect()
    }

    /// Stops every monitor and waits (up to two seconds each) until their ffmpeg is gone.
    pub async fn shutdown(&self) {
        let all: Vec<Running> = self
            .inner
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|(_, r)| r)
            .collect();
        for r in &all {
            r.cancel.cancel();
        }
        for r in all {
            let _ = tokio::time::timeout(Duration::from_secs(2), r.task).await;
        }
        self.inner
            .handles
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests;
