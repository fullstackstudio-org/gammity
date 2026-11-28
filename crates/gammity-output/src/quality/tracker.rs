//! The quality state of one stream: turns filter reports and keyframe checks into states
//! (black, frozen, silent, loud, quiet) and start/end transitions.
//!
//! Pure: time comes in as Unix milliseconds, nothing here does I/O. Minimum durations are
//! applied here where ffmpeg does not do it (black picture edges, keyframe checks); the
//! `freezedetect` and `silencedetect` reports already come after their minimum duration.
//!
//! A frozen picture that is also black (a black picture never changes) is not reported
//! separately: its `freeze_start` waits until the black ends and the picture is still frozen.

use std::collections::VecDeque;

use gammity_core::StreamEventKind;

use super::parse::FfEvent;

/// Short-term loudness below this (LUFS) is no measurement: the start of the measurement
/// (ebur128 reports -120.7) or silence.
const NO_LOUDNESS_LUFS: f64 = -70.0;
/// Seconds of short-term loudness kept per track (one value per second).
pub const HISTORY_S: usize = 300;
/// A keyframe picture is black when this share of its pixels is.
const BLACK_PIXEL_SHARE: f64 = 0.98;
/// Two keyframe pictures are the same when the luma differs by at most this much per pixel
/// on average (out of 255).
pub const FREEZE_TOLERANCE: f64 = 1.0;
/// A freeze hidden by a black picture is announced only when it still lasts this long (ms)
/// after the black ended (the frame that ends the black usually ends the freeze too).
const UNMASK_DELAY_MS: u64 = 1000;

/// Thresholds, from the stream's effective quality settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// Black pixel threshold (share of the luma range).
    pub black_threshold: f64,
    /// Minimum black duration, ms.
    pub black_min_ms: u64,
    /// Minimum frozen duration, ms.
    pub freeze_min_ms: u64,
    /// Minimum silence duration, ms (applied by ffmpeg; used for the since time).
    pub silence_min_ms: u64,
    /// Whether loudness is judged.
    pub loudness: bool,
    /// Target loudness, LUFS.
    pub target_lufs: f64,
    /// Allowed distance, LU.
    pub tolerance_lu: f64,
    /// Minimum out-of-range duration, ms.
    pub loudness_min_ms: u64,
}

/// Where the loudness of a track is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoudnessState {
    /// Within the tolerance (or nothing measured).
    #[default]
    InRange,
    /// Louder than the target plus the tolerance.
    Loud,
    /// Quieter than the target minus the tolerance.
    Quiet,
}

impl LoudnessState {
    /// Stable lowercase name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InRange => "in_range",
            Self::Loud => "loud",
            Self::Quiet => "quiet",
        }
    }
}

/// A state change worth an event.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    /// What happened.
    pub kind: StreamEventKind,
    /// The audio PID, for audio events.
    pub pid: Option<u16>,
    /// When the condition began, Unix ms (for end events: when it ended).
    pub since_ms: u64,
    /// For end events: when the condition began.
    pub started_ms: Option<u64>,
    /// For loudness events: loud or quiet.
    pub loudness: Option<LoudnessState>,
    /// For people.
    pub reason: String,
}

/// A condition that has to last a minimum time before it counts.
#[derive(Debug, Clone, Copy, Default)]
struct Edge {
    /// Seen since, not yet long enough.
    pending: Option<u64>,
    /// Counts since.
    active: Option<u64>,
}

impl Edge {
    fn raw_on(&mut self, at: u64) {
        if self.active.is_none() && self.pending.is_none() {
            self.pending = Some(at);
        }
    }

    /// Clears the condition; the start time when it was active.
    fn off(&mut self) -> Option<u64> {
        self.pending = None;
        self.active.take()
    }

    /// Activates a pending condition that lasted `min` ms; its start time when it did.
    fn poll(&mut self, now: u64, min: u64) -> Option<u64> {
        let p = self.pending?;
        if now.saturating_sub(p) >= min {
            self.pending = None;
            self.active = Some(p);
            return Some(p);
        }
        None
    }

    fn activate(&mut self, since: u64) -> bool {
        self.pending = None;
        if self.active.is_some() {
            return false;
        }
        self.active = Some(since);
        true
    }
}

/// Latest loudness values of a track.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LoudnessValues {
    /// Momentary loudness, LUFS.
    pub momentary: f64,
    /// Short-term loudness, LUFS.
    pub short_term: f64,
    /// Integrated loudness, LUFS.
    pub integrated: f64,
    /// True peak, dBTP.
    pub true_peak: Option<f64>,
}

/// State of one audio track.
#[derive(Debug, Clone)]
pub struct TrackState {
    /// PID.
    pub pid: u16,
    /// ISO 639 language, when the PMT names one.
    pub language: Option<String>,
    /// Codec name.
    pub codec: String,
    /// Silent since (Unix ms).
    pub silent: Option<u64>,
    /// Latest loudness values.
    pub values: Option<LoudnessValues>,
    /// Loudness state.
    pub state: LoudnessState,
    /// Since when the loudness is out of range.
    pub state_since: Option<u64>,
    pending: Option<(LoudnessState, u64)>,
    /// Short-term loudness once per second: `(Unix ms, LUFS)` (`None`: no measurement).
    pub history: VecDeque<(u64, Option<f32>)>,
}

impl TrackState {
    fn new(pid: u16, language: Option<String>, codec: String) -> Self {
        Self {
            pid,
            language,
            codec,
            silent: None,
            values: None,
            state: LoudnessState::InRange,
            state_since: None,
            pending: None,
            history: VecDeque::new(),
        }
    }

    fn label(&self) -> String {
        match &self.language {
            Some(l) => format!("audio PID {} ({l})", self.pid),
            None => format!("audio PID {}", self.pid),
        }
    }
}

/// The overall quality state of a stream, most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum QualityLevel {
    /// Nothing can be checked (no ffmpeg, no data, or the checks keep failing).
    Unavailable,
    /// Black picture.
    Black,
    /// Frozen picture.
    Frozen,
    /// An audio track is silent.
    Silent,
    /// An audio track is too loud.
    Loud,
    /// An audio track is too quiet.
    Quiet,
    /// Nothing wrong.
    Ok,
}

impl QualityLevel {
    /// Stable lowercase name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Black => "black",
            Self::Frozen => "frozen",
            Self::Silent => "silent",
            Self::Loud => "loud",
            Self::Quiet => "quiet",
            Self::Ok => "ok",
        }
    }
}

/// Fraction of black pixels of a grey (luma) picture with limited range (16 to 235).
#[must_use]
pub fn black_share(luma: &[u8], threshold: f64) -> f64 {
    if luma.is_empty() {
        return 0.0;
    }
    let limit = 16.0 + threshold.clamp(0.0, 1.0) * 219.0;
    let black = luma.iter().filter(|&&y| f64::from(y) <= limit).count();
    #[allow(clippy::cast_precision_loss)]
    let share = black as f64 / luma.len() as f64;
    share
}

/// Mean absolute luma difference per pixel of two pictures of the same size (`None` when
/// the sizes differ).
#[must_use]
pub fn mean_abs_diff(a: &[u8], b: &[u8]) -> Option<f64> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| u64::from(x.abs_diff(y)))
        .sum();
    #[allow(clippy::cast_precision_loss)]
    let mean = sum as f64 / a.len() as f64;
    Some(mean)
}

/// See the module documentation.
#[derive(Debug, Clone)]
pub struct Tracker {
    th: Thresholds,
    black: Edge,
    freeze: Edge,
    /// The active freeze was reported (it is not while the picture is black).
    freeze_reported: bool,
    /// A hidden freeze is not announced before this time (Unix ms).
    unmask_at: Option<u64>,
    prev: Option<(u64, Vec<u8>)>,
    tracks: Vec<TrackState>,
}

impl Tracker {
    /// A tracker with nothing seen yet.
    #[must_use]
    pub fn new(th: Thresholds) -> Self {
        Self {
            th,
            black: Edge::default(),
            freeze: Edge::default(),
            freeze_reported: false,
            unmask_at: None,
            prev: None,
            tracks: Vec::new(),
        }
    }

    /// The thresholds in force.
    #[must_use]
    pub fn thresholds(&self) -> &Thresholds {
        &self.th
    }

    /// The audio tracks being checked.
    #[must_use]
    pub fn tracks(&self) -> &[TrackState] {
        &self.tracks
    }

    /// Black since (Unix ms).
    #[must_use]
    pub fn black_since(&self) -> Option<u64> {
        self.black.active
    }

    /// Frozen since (Unix ms).
    #[must_use]
    pub fn frozen_since(&self) -> Option<u64> {
        self.freeze.active
    }

    /// Silent since: the earliest silent track.
    #[must_use]
    pub fn silent_since(&self) -> Option<u64> {
        self.tracks.iter().filter_map(|t| t.silent).min()
    }

    /// The loudness state of the stream (the earliest track out of range) and since when.
    #[must_use]
    pub fn loudness(&self) -> Option<(LoudnessState, u64)> {
        self.tracks
            .iter()
            .filter_map(|t| t.state_since.map(|s| (t.state, s)))
            .min_by_key(|(_, s)| *s)
    }

    /// The overall level (without `unavailable`, which the monitor decides).
    #[must_use]
    pub fn level(&self) -> QualityLevel {
        if self.black.active.is_some() {
            QualityLevel::Black
        } else if self.freeze.active.is_some() {
            QualityLevel::Frozen
        } else if self.silent_since().is_some() {
            QualityLevel::Silent
        } else {
            match self.loudness() {
                Some((LoudnessState::Loud, _)) => QualityLevel::Loud,
                Some((LoudnessState::Quiet, _)) => QualityLevel::Quiet,
                _ => QualityLevel::Ok,
            }
        }
    }

    /// Sets the audio tracks (PID, language, codec); tracks that stay keep their state, the
    /// state of tracks that go away is dropped without events.
    pub fn set_tracks(&mut self, tracks: Vec<(u16, Option<String>, String)>) {
        let mut old = std::mem::take(&mut self.tracks);
        for (pid, language, codec) in tracks {
            let t = match old.iter().position(|t| t.pid == pid) {
                Some(i) => {
                    let mut t = old.swap_remove(i);
                    t.language = language;
                    t.codec = codec;
                    t
                }
                None => TrackState::new(pid, language, codec),
            };
            self.tracks.push(t);
        }
    }

    /// A report of the persistent ffmpeg.
    pub fn on_ff(&mut self, ev: FfEvent, now: u64) -> Vec<Transition> {
        let mut out = Vec::new();
        match ev {
            FfEvent::BlackStart => self.black.raw_on(now),
            FfEvent::BlackEnd => self.black_off(now, &mut out),
            FfEvent::FreezeStart { .. } => {
                if self
                    .freeze
                    .activate(now.saturating_sub(self.th.freeze_min_ms))
                {
                    self.freeze_reported = false;
                    self.announce_freeze(now, &mut out);
                }
            }
            FfEvent::FreezeEnd => self.freeze_off(now, &mut out),
            FfEvent::SilenceStart { pid, .. } => {
                let min = self.th.silence_min_ms;
                if let Some(t) = self.tracks.iter_mut().find(|t| t.pid == pid)
                    && t.silent.is_none()
                {
                    let since = now.saturating_sub(min);
                    t.silent = Some(since);
                    // Silence is not a loudness problem.
                    t.pending = None;
                    if let Some(loud_since) = t.state_since.take() {
                        out.push(Transition {
                            kind: StreamEventKind::LoudnessInRange,
                            pid: Some(pid),
                            since_ms: now,
                            started_ms: Some(loud_since),
                            loudness: Some(t.state),
                            reason: format!("{} went silent", t.label()),
                        });
                    }
                    t.state = LoudnessState::InRange;
                    out.push(Transition {
                        kind: StreamEventKind::SilenceStart,
                        pid: Some(pid),
                        since_ms: since,
                        started_ms: None,
                        loudness: None,
                        reason: format!("{} is silent", t.label()),
                    });
                }
            }
            FfEvent::SilenceEnd { pid } => {
                if let Some(t) = self.tracks.iter_mut().find(|t| t.pid == pid)
                    && let Some(since) = t.silent.take()
                {
                    out.push(Transition {
                        kind: StreamEventKind::SilenceEnd,
                        pid: Some(pid),
                        since_ms: now,
                        started_ms: Some(since),
                        loudness: None,
                        reason: format!("{} has sound again after {}", t.label(), secs(now, since)),
                    });
                }
            }
            FfEvent::Loudness {
                pid,
                momentary,
                short_term,
                integrated,
                true_peak,
            } => self.on_loudness(
                pid,
                LoudnessValues {
                    momentary,
                    short_term,
                    integrated,
                    true_peak,
                },
                now,
                &mut out,
            ),
        }
        out.extend(self.poll(now));
        out
    }

    /// The result of a keyframe check: the small grey picture of the latest keyframe.
    pub fn on_luma(&mut self, luma: &[u8], now: u64) -> Vec<Transition> {
        let mut out = Vec::new();
        let same = self
            .prev
            .as_ref()
            .and_then(|(_, p)| mean_abs_diff(p, luma))
            .is_some_and(|d| d <= FREEZE_TOLERANCE);
        // A change of picture ends a freeze before the black state is looked at, so a freeze
        // hidden by a black picture is not announced when the black ends with a new picture.
        if !same {
            self.freeze_off(now, &mut out);
            self.prev = Some((now, luma.to_vec()));
        }
        if black_share(luma, self.th.black_threshold) >= BLACK_PIXEL_SHARE {
            self.black.raw_on(now);
        } else {
            self.black_off(now, &mut out);
        }
        if same {
            let since = self.prev.as_ref().map_or(now, |(t, _)| *t);
            self.freeze.raw_on(since);
        }
        out.extend(self.poll(now));
        out
    }

    /// Applies the minimum durations; call about once a second.
    pub fn poll(&mut self, now: u64) -> Vec<Transition> {
        let mut out = Vec::new();
        if let Some(since) = self.black.poll(now, self.th.black_min_ms) {
            out.push(Transition {
                kind: StreamEventKind::BlackStart,
                pid: None,
                since_ms: since,
                started_ms: None,
                loudness: None,
                reason: "the picture is black".to_owned(),
            });
        }
        if self.freeze.poll(now, self.th.freeze_min_ms).is_some() {
            self.freeze_reported = false;
        }
        self.announce_freeze(now, &mut out);
        out
    }

    /// Monitoring stopped or restarted (`why`): every open condition ends.
    pub fn interrupt(&mut self, now: u64, why: &str) -> Vec<Transition> {
        let mut out = Vec::new();
        if let Some(since) = self.black.off() {
            out.push(end(StreamEventKind::BlackEnd, None, now, since, why));
        }
        let reported = std::mem::take(&mut self.freeze_reported);
        if let Some(since) = self.freeze.off()
            && reported
        {
            out.push(end(StreamEventKind::FreezeEnd, None, now, since, why));
        }
        for t in &mut self.tracks {
            if let Some(since) = t.silent.take() {
                out.push(end(
                    StreamEventKind::SilenceEnd,
                    Some(t.pid),
                    now,
                    since,
                    why,
                ));
            }
            t.pending = None;
            if let Some(since) = t.state_since.take() {
                out.push(end(
                    StreamEventKind::LoudnessInRange,
                    Some(t.pid),
                    now,
                    since,
                    why,
                ));
            }
            t.state = LoudnessState::InRange;
            t.values = None;
        }
        self.prev = None;
        out
    }

    fn black_off(&mut self, now: u64, out: &mut Vec<Transition>) {
        let was_pending = self.black.pending.is_some();
        let ended = self.black.off();
        if was_pending || ended.is_some() {
            self.unmask_at = Some(now + UNMASK_DELAY_MS);
        }
        if let Some(since) = ended {
            out.push(Transition {
                kind: StreamEventKind::BlackEnd,
                pid: None,
                since_ms: now,
                started_ms: Some(since),
                loudness: None,
                reason: format!("the picture is back after {}", secs(now, since)),
            });
        }
    }

    fn freeze_off(&mut self, now: u64, out: &mut Vec<Transition>) {
        let reported = std::mem::take(&mut self.freeze_reported);
        if let Some(since) = self.freeze.off()
            && reported
        {
            out.push(Transition {
                kind: StreamEventKind::FreezeEnd,
                pid: None,
                since_ms: now,
                started_ms: Some(since),
                loudness: None,
                reason: format!("the picture moves again after {}", secs(now, since)),
            });
        }
    }

    fn announce_freeze(&mut self, now: u64, out: &mut Vec<Transition>) {
        if let Some(since) = self.freeze.active
            && !self.freeze_reported
            && self.unmask_at.is_none_or(|t| now >= t)
            && self.black.active.is_none()
            && self.black.pending.is_none()
        {
            self.freeze_reported = true;
            out.push(Transition {
                kind: StreamEventKind::FreezeStart,
                pid: None,
                since_ms: since,
                started_ms: None,
                loudness: None,
                reason: "the picture is frozen".to_owned(),
            });
        }
    }

    fn on_loudness(&mut self, pid: u16, v: LoudnessValues, now: u64, out: &mut Vec<Transition>) {
        let th = self.th;
        let Some(t) = self.tracks.iter_mut().find(|t| t.pid == pid) else {
            return;
        };
        t.values = Some(v);
        let measured = v.short_term.is_finite() && v.short_term >= NO_LOUDNESS_LUFS;
        if t.history
            .back()
            .is_none_or(|(at, _)| now.saturating_sub(*at) >= 1000)
        {
            #[allow(clippy::cast_possible_truncation)]
            t.history
                .push_back((now, measured.then_some(v.short_term as f32)));
            while t.history.len() > HISTORY_S {
                t.history.pop_front();
            }
        }
        if !th.loudness {
            return;
        }
        let dir = if !measured || t.silent.is_some() {
            LoudnessState::InRange
        } else if v.short_term > th.target_lufs + th.tolerance_lu {
            LoudnessState::Loud
        } else if v.short_term < th.target_lufs - th.tolerance_lu {
            LoudnessState::Quiet
        } else {
            LoudnessState::InRange
        };
        if dir == LoudnessState::InRange {
            t.pending = None;
            if let Some(since) = t.state_since.take() {
                let reason = if measured {
                    format!(
                        "{} is back in range after {}: {:.1} LUFS short-term",
                        t.label(),
                        secs(now, since),
                        v.short_term
                    )
                } else {
                    format!("{} has no measurable loudness", t.label())
                };
                out.push(Transition {
                    kind: StreamEventKind::LoudnessInRange,
                    pid: Some(pid),
                    since_ms: now,
                    started_ms: Some(since),
                    loudness: Some(t.state),
                    reason,
                });
            }
            t.state = LoudnessState::InRange;
            return;
        }
        if dir == t.state {
            t.pending = None;
            return;
        }
        match t.pending {
            Some((d, since)) if d == dir => {
                if now.saturating_sub(since) >= th.loudness_min_ms {
                    t.pending = None;
                    t.state = dir;
                    t.state_since = Some(since);
                    let word = if dir == LoudnessState::Loud {
                        "too loud"
                    } else {
                        "too quiet"
                    };
                    out.push(Transition {
                        kind: StreamEventKind::LoudnessOutOfRange,
                        pid: Some(pid),
                        since_ms: since,
                        started_ms: None,
                        loudness: Some(dir),
                        reason: format!(
                            "{} is {word}: {:.1} LUFS short-term, target {:.1} ± {:.1} LU",
                            t.label(),
                            v.short_term,
                            th.target_lufs,
                            th.tolerance_lu
                        ),
                    });
                }
            }
            _ => t.pending = Some((dir, now)),
        }
    }
}

fn end(kind: StreamEventKind, pid: Option<u16>, now: u64, since: u64, why: &str) -> Transition {
    Transition {
        kind,
        pid,
        since_ms: now,
        started_ms: Some(since),
        loudness: None,
        reason: format!("{why} (after {})", secs(now, since)),
    }
}

/// `4.2 s` between two Unix ms times.
fn secs(now: u64, since: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let s = now.saturating_sub(since) as f64 / 1000.0;
    format!("{s:.1} s")
}
