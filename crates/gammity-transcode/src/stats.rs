//! Counters, progress and the status shown for a transcoder (task 13.4).
//!
//! Counters are atomics: the feeder and the rendition readers touch them per chunk, so they take
//! no lock. Progress (from `-progress pipe:2`) and the kept stderr lines are written by the
//! stderr reader only, a few times a second, behind a plain mutex that is never held across an
//! await point.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use gammity_core::stats::Counter;
use serde::Serialize;

/// How many stderr lines that are not progress are kept per transcoder.
pub const KEPT_LINES: usize = 50;

/// Longest stderr line kept; longer lines are cut (the rest of the line is discarded).
pub const MAX_LINE: usize = 1024;

/// Milliseconds since the Unix epoch.
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Lifecycle state of a transcoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscoderState {
    /// No rendition has demand; no process runs.
    Idle,
    /// Wanted, but `settings.transcoding.max_processes` workers run already.
    Queued,
    /// Waiting for the source stream, building the command or starting ffmpeg.
    Starting,
    /// ffmpeg runs and delivers.
    Running,
    /// The worker failed; it is started again after a delay (1 to 30 s, doubling).
    Backoff,
    /// The worker cannot run with this configuration or device (a missing encoder, a bad
    /// device, a command that cannot be built). Tried again every 60 s and on a config change.
    Failed,
    /// ffmpeg is missing. Tried again every 60 s and on a config change.
    Unavailable,
    /// `enabled: false`.
    Disabled,
    /// A capture input (AD-74) whose device is missing or held by something else; looked for
    /// again every second, so plugging the device in (or the other program letting go)
    /// resumes the input.
    WaitingForDevice,
}

impl TranscoderState {
    /// Every state, for metrics.
    pub const ALL: [Self; 9] = [
        Self::Idle,
        Self::Queued,
        Self::Starting,
        Self::Running,
        Self::Backoff,
        Self::Failed,
        Self::Unavailable,
        Self::Disabled,
        Self::WaitingForDevice,
    ];

    /// Stable lowercase name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Queued => "queued",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Backoff => "backoff",
            Self::Failed => "failed",
            Self::Unavailable => "unavailable",
            Self::Disabled => "disabled",
            Self::WaitingForDevice => "waiting_for_device",
        }
    }
}

/// Counters of one transcoder; they survive worker restarts and config changes.
#[derive(Debug, Default)]
pub struct TranscoderStats {
    /// Worker processes started.
    pub starts: Counter,
    /// Workers that ended without being asked to (crash, exit, watchdog, stall).
    pub failures: Counter,
    /// Workers killed because they stopped reading their stdin for the stall time.
    pub stdin_stalls: Counter,
    /// Workers killed because no rendition delivered while input flowed.
    pub output_stalls: Counter,
    /// Chunks of the source stream written to ffmpeg.
    pub input_chunks: Counter,
    /// Bytes of the source stream written to ffmpeg.
    pub input_bytes: Counter,
    /// Chunks of the source stream lost because the feeder lagged behind the stream bus.
    pub input_lagged: Counter,
    /// Chunks dropped because ffmpeg's stdin buffer was full.
    pub input_dropped: Counter,
    /// Panics of the supervisor task (contained; the transcoder restarts).
    pub panics: Counter,
    /// Jumps of the source timeline (PCR/PTS/DTS) folded into a continuous one before ffmpeg.
    pub timeline_jumps: Counter,
    /// Last moment a chunk was written to ffmpeg, Unix milliseconds (0: never).
    pub last_input_ms: AtomicU64,
}

/// Counters of one rendition; they survive worker restarts.
#[derive(Debug, Default)]
pub struct RenditionStats {
    /// Chunks published on the rendition bus.
    pub chunks: Counter,
    /// Bytes published on the rendition bus.
    pub bytes: Counter,
    /// Bytes ffmpeg wrote that were not part of an aligned TS packet.
    pub dropped_bytes: Counter,
    /// Last moment ffmpeg delivered on this rendition, Unix milliseconds (0: never).
    pub last_output_ms: AtomicU64,
    /// Audio/video drift of a capture rendition in milliseconds (see
    /// `crate::capture::av`); only meaningful while `av_drift_known`.
    pub av_drift_ms: AtomicI64,
    /// `av_drift_ms` holds a measurement of the current run.
    pub av_drift_known: AtomicBool,
}

impl RenditionStats {
    pub(crate) fn touch(&self, now: u64) {
        self.last_output_ms.store(now, Ordering::Relaxed);
    }
}

/// The latest `-progress` block of ffmpeg.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Progress {
    /// Frames encoded so far (of the first output).
    pub frame: Option<u64>,
    /// Encoding frame rate.
    pub fps: Option<f64>,
    /// Speed relative to real time (1.0 is real time).
    pub speed: Option<f64>,
    /// Output bitrate in kbit/s, as ffmpeg reports it.
    pub bitrate_kbps: Option<f64>,
    /// Frames dropped by ffmpeg.
    pub drop_frames: Option<u64>,
    /// Frames duplicated by ffmpeg.
    pub dup_frames: Option<u64>,
    /// When this block arrived, Unix milliseconds.
    pub at_ms: u64,
}

/// Collects `key=value` lines of ffmpeg's `-progress` output into [`Progress`] blocks.
#[derive(Debug, Default)]
pub struct ProgressParser {
    current: Progress,
}

/// The keys ffmpeg writes in a `-progress` block (ffmpeg 4 to 8).
const PROGRESS_KEYS: &[&str] = &[
    "frame",
    "fps",
    "bitrate",
    "total_size",
    "out_time_us",
    "out_time_ms",
    "out_time",
    "dup_frames",
    "drop_frames",
    "speed",
    "progress",
];

impl ProgressParser {
    /// Feeds one line. Returns `None` when the line is not progress (a log line), else
    /// `Some(block)` where `block` is the finished block at the end of a block
    /// (`progress=...`) and `None` inside one.
    pub fn line(&mut self, line: &str) -> Option<Option<Progress>> {
        let (key, value) = line.split_once('=')?;
        let key = key.trim();
        if !(PROGRESS_KEYS.contains(&key) || key.starts_with("stream_")) {
            return None;
        }
        let value = value.trim();
        match key {
            "frame" => self.current.frame = value.parse().ok(),
            "fps" => self.current.fps = value.parse().ok(),
            "bitrate" => {
                self.current.bitrate_kbps = value.trim_end_matches("kbits/s").trim().parse().ok();
            }
            "dup_frames" => self.current.dup_frames = value.parse().ok(),
            "drop_frames" => self.current.drop_frames = value.parse().ok(),
            "speed" => self.current.speed = value.trim_end_matches('x').trim().parse().ok(),
            "progress" => {
                let mut done = std::mem::take(&mut self.current);
                done.at_ms = now_ms();
                return Some(Some(done));
            }
            _ => {}
        }
        Some(None)
    }
}

/// One kept stderr line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    /// When it arrived, Unix milliseconds.
    pub at_ms: u64,
    /// The text (at most [`MAX_LINE`] bytes).
    pub text: String,
}

/// The status of one rendition.
#[derive(Debug, Clone, Serialize)]
pub struct RenditionStatus {
    /// Rendition id.
    pub id: String,
    /// `transcode` inputs that read it right now.
    pub subscribers: usize,
    /// Chunks published.
    pub chunks: u64,
    /// Bytes published.
    pub bytes: u64,
    /// Bytes that were not part of an aligned packet.
    pub dropped_bytes: u64,
    /// Last moment ffmpeg delivered on it, Unix milliseconds.
    pub last_output_ms: Option<u64>,
    /// The video encoder of the running command (`null` for `video: "copy"`).
    pub encoder: Option<String>,
    /// What the command builder left out or could not do for this rendition.
    pub notes: Vec<String>,
    /// The fallback of a rendition of an inline stream (AD-75a): what plays while the worker
    /// is down. Absent when the rendition has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<crate::fallback::FallbackStatus>,
}

/// Counters of a transcoder as the API shows them.
#[derive(Debug, Clone, Serialize)]
pub struct StatsView {
    /// Worker processes started.
    pub starts: u64,
    /// Workers that ended without being asked to.
    pub failures: u64,
    /// Workers killed because they stopped reading their input.
    pub stdin_stalls: u64,
    /// Workers killed because they stopped delivering.
    pub output_stalls: u64,
    /// Chunks written to ffmpeg.
    pub input_chunks: u64,
    /// Bytes written to ffmpeg.
    pub input_bytes: u64,
    /// Chunks lost because the feeder lagged behind the source stream.
    pub input_lagged: u64,
    /// Chunks dropped because ffmpeg's input buffer was full.
    pub input_dropped: u64,
    /// Contained panics of the supervisor.
    pub panics: u64,
    /// Jumps of the source timeline folded before ffmpeg (a looping file, an encoder restart).
    pub timeline_jumps: u64,
}

impl TranscoderStats {
    /// The counters as the API shows them.
    #[must_use]
    pub fn view(&self) -> StatsView {
        StatsView {
            starts: self.starts.get(),
            failures: self.failures.get(),
            stdin_stalls: self.stdin_stalls.get(),
            output_stalls: self.output_stalls.get(),
            input_chunks: self.input_chunks.get(),
            input_bytes: self.input_bytes.get(),
            input_lagged: self.input_lagged.get(),
            input_dropped: self.input_dropped.get(),
            panics: self.panics.get(),
            timeline_jumps: self.timeline_jumps.get(),
        }
    }
}

/// The status of a transcoder (`GET /transcoders/{id}`).
#[derive(Debug, Clone, Serialize)]
pub struct TranscoderStatus {
    /// Transcoder id.
    pub id: String,
    /// Id of the source stream.
    pub source: String,
    /// The stream this transcoder belongs to when it is the transcoder of a stream transcoded
    /// inline (AD-75, `<stream>~transcode`); absent for a transcoder of `transcoders[]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    /// Whether the transcoder is enabled.
    pub enabled: bool,
    /// Current state.
    pub state: TranscoderState,
    /// Why it is in this state (`null` when there is nothing to say).
    pub reason: Option<String>,
    /// Since when it is in this state, Unix milliseconds.
    pub since_ms: u64,
    /// Process id of the running ffmpeg.
    pub pid: Option<u32>,
    /// When the running worker started, Unix milliseconds.
    pub started_ms: Option<u64>,
    /// Restarts since gammity started (worker starts after the first).
    pub restarts: u64,
    /// When the next start is due in `backoff`, `failed` and `unavailable`, Unix milliseconds.
    pub retry_at_ms: Option<u64>,
    /// The latest progress of the running worker.
    pub progress: Option<Progress>,
    /// The renditions.
    pub renditions: Vec<RenditionStatus>,
    /// Counters.
    pub stats: StatsView,
    /// The arguments of the running (or last) ffmpeg command, without the program.
    pub command: Vec<String>,
    /// Notes about the whole transcoder (for example a hardware pipeline that runs on the CPU).
    pub notes: Vec<String>,
    /// The pipeline of the running (or last) command: `none` (software) or the hardware family
    /// (`nvenc`, `qsv`, `vaapi`, `amf`).
    pub hw: Option<String>,
    /// The GPU it runs on (`nvidia:0`, a render node).
    pub device: Option<String>,
    /// The second GPU of a split ladder (`on_full: "split"`).
    pub split_device: Option<String>,
    /// Where the source is decoded: `software`, `cuda`, `vaapi`, `qsv (h264_qsv)`.
    pub decoder: Option<String>,
    /// Where frames go through system memory on a hardware pipeline (empty: all on the device).
    pub sw_hops: Vec<String>,
    /// The last stderr lines of ffmpeg that were not progress (at most 50).
    pub log: Vec<LogLine>,
}

/// The mutable part of the status, written by the supervisor and the stderr reader.
#[derive(Debug)]
pub(crate) struct StatusCell {
    pub(crate) state: TranscoderState,
    pub(crate) reason: Option<String>,
    pub(crate) since_ms: u64,
    pub(crate) pid: Option<u32>,
    pub(crate) started_ms: Option<u64>,
    pub(crate) retry_at_ms: Option<u64>,
    pub(crate) progress: Option<Progress>,
    pub(crate) command: Vec<String>,
    pub(crate) notes: Vec<String>,
    /// The pipeline of the running (or last) command.
    pub(crate) pipeline: Option<crate::command::PipelineSummary>,
    /// Per rendition id: encoder and notes of the running command.
    pub(crate) rendition_info: Vec<(String, Option<String>, Vec<String>)>,
    pub(crate) log: VecDeque<LogLine>,
}

impl Default for StatusCell {
    fn default() -> Self {
        Self {
            state: TranscoderState::Idle,
            reason: None,
            since_ms: now_ms(),
            pid: None,
            started_ms: None,
            retry_at_ms: None,
            progress: None,
            command: Vec::new(),
            notes: Vec::new(),
            pipeline: None,
            rendition_info: Vec::new(),
            log: VecDeque::with_capacity(KEPT_LINES),
        }
    }
}

impl StatusCell {
    pub(crate) fn push_line(&mut self, text: String) {
        if self.log.len() >= KEPT_LINES {
            self.log.pop_front();
        }
        self.log.push_back(LogLine {
            at_ms: now_ms(),
            text,
        });
    }
}

/// A mutex around the status that ignores poisoning (a panic elsewhere must not hide the
/// status).
#[derive(Debug, Default)]
pub(crate) struct StatusLock(Mutex<StatusCell>);

impl StatusLock {
    pub(crate) fn lock(&self) -> MutexGuard<'_, StatusCell> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_blocks_are_collected_and_log_lines_pass_through() {
        let mut p = ProgressParser::default();
        assert_eq!(p.line("frame=250"), Some(None));
        assert_eq!(p.line("fps=25.03"), Some(None));
        assert_eq!(p.line("stream_0_0_q=28.0"), Some(None));
        assert_eq!(p.line("bitrate=1834.2kbits/s"), Some(None));
        assert_eq!(p.line("speed=0.998x"), Some(None));
        assert_eq!(p.line("drop_frames=2"), Some(None));
        let block = p.line("progress=continue").flatten().expect("block");
        assert_eq!(block.frame, Some(250));
        assert_eq!(block.fps, Some(25.03));
        assert_eq!(block.speed, Some(0.998));
        assert_eq!(block.bitrate_kbps, Some(1834.2));
        assert_eq!(block.drop_frames, Some(2));
        // A log line, also one with an equals sign in it.
        assert_eq!(p.line("[mpegts @ 0x5] Packet corrupt (stream = 0)"), None);
        assert_eq!(p.line("Unknown encoder 'libfoo'"), None);
        assert_eq!(p.line("speed=N/A"), Some(None));
        let block = p.line("progress=end").flatten().expect("block");
        assert_eq!(block.speed, None);
        assert_eq!(block.frame, None);
    }

    #[test]
    fn the_log_keeps_the_last_lines() {
        let mut cell = StatusCell::default();
        for i in 0..(KEPT_LINES + 10) {
            cell.push_line(format!("line {i}"));
        }
        assert_eq!(cell.log.len(), KEPT_LINES);
        assert_eq!(cell.log.front().map(|l| l.text.as_str()), Some("line 10"));
    }
}
