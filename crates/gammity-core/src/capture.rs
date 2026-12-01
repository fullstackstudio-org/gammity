//! What a capture input (AD-74, V4L2 video and ALSA audio) reports about its device: the
//! snapshot a [`crate::SourceFactory`] hands to the API next to the figures of the other input
//! kinds. The supervision lives in `gammity-transcode`; this is only the shape of the report.

/// The video format a capture device negotiated, as ffmpeg reports it when it opens the device.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CaptureVideo {
    /// `yuyv`, `mjpeg`, `nv12`, `h264` or the raw ffmpeg name of anything else.
    pub format: String,
    /// Width in pixels.
    pub width: Option<u32>,
    /// Height in pixels.
    pub height: Option<u32>,
    /// Frame rate the device delivers.
    pub fps: Option<f64>,
}

/// The audio format of the ALSA device.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CaptureAudio {
    /// Sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Number of channels.
    pub channels: Option<u32>,
}

/// The state and figures of one capture input.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CaptureReport {
    /// `idle`, `queued`, `starting`, `running`, `backoff`, `failed`, `unavailable`,
    /// `disabled` or `waiting_for_device` (the device is missing or busy; retried every
    /// second).
    pub state: String,
    /// Why the input is in this state (`null` when there is nothing to say).
    pub reason: Option<String>,
    /// The configured video device.
    pub video_device: String,
    /// The device node the configured path points at, when it is a symlink that resolves.
    pub resolved_device: Option<String>,
    /// The name the kernel gives the video device (`/sys/class/video4linux/*/name`).
    pub device_name: Option<String>,
    /// The configured ALSA device.
    pub audio_device: Option<String>,
    /// The negotiated video format; `None` until the first run.
    pub video: Option<CaptureVideo>,
    /// The negotiated audio format; `None` until the first run or without audio.
    pub audio: Option<CaptureAudio>,
    /// Frames ffmpeg dropped (it could not keep up with the device).
    pub dropped_frames: u64,
    /// Frames ffmpeg duplicated to fill gaps.
    pub duplicated_frames: u64,
    /// How far the audio and video timestamps moved apart since the worker started, in
    /// milliseconds (positive: the audio runs ahead). `None` before both have been seen.
    pub av_drift_ms: Option<i64>,
    /// Worker starts after the first one.
    pub restarts: u64,
    /// The video encoder of the running command (`null` for a passthrough).
    pub encoder: Option<String>,
    /// The hardware pipeline of the running command (`nvenc`, `qsv`, `vaapi`, `amf`), if any.
    pub hw: Option<String>,
    /// When the next attempt is due while waiting or in backoff, Unix milliseconds.
    pub retry_at_ms: Option<u64>,
}
