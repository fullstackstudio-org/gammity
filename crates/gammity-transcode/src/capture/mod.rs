//! Capture inputs (AD-74): V4L2 video and ALSA audio devices as the source of a stream.
//!
//! A `capture` input is run by the transcoder machinery: the [`manager`](crate::manager) holds
//! one supervised ffmpeg worker per capture input, started while the stream has demand, with
//! a device input stage (`-f v4l2`, `-f alsa`) in front of the usual encode graph and one
//! MPEG-TS output that becomes the bus of the stream. What is specific to devices lives here:
//!
//! - [`CaptureSpec`]: the device settings and the input stage of the ffmpeg command;
//! - [`discovery`]: listing devices from sysfs, `/dev/v4l/by-id` and ffmpeg (no ioctl FFI);
//! - [`locks`]: the runtime lock that lets one device feed one input;
//! - [`stderr`]: reading the negotiated format and the noise out of ffmpeg's log;
//! - [`av`]: the audio/video offset of the delivered stream.
//!
//! gammity itself never opens a capture device; only the ffmpeg worker does, and only while the
//! stream runs.

pub mod av;
pub mod discovery;
pub mod locks;
pub mod stderr;

use gammity_config::model::{CaptureFormat, CaptureInput, Fps};

use crate::command::{FieldOrder, SourceCodec, SourceFacts};

/// The device settings of one capture input, as the worker needs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSpec {
    /// The stream that owns the input (it names the stream in events).
    pub stream: String,
    /// The input id.
    pub input: String,
    /// The V4L2 device path.
    pub video_device: String,
    /// The ALSA device, if the input has audio.
    pub audio_device: Option<String>,
    /// The format asked of the device.
    pub format: CaptureFormat,
    /// Capture width.
    pub width: Option<u32>,
    /// Capture height.
    pub height: Option<u32>,
    /// Capture frame rate.
    pub fps: Option<u32>,
}

/// Reads of the audio ring buffer queue deeper than ffmpeg's default of 8 packets, so a
/// stalled encoder does not drop samples at once.
const VIDEO_QUEUE: &str = "512";
const AUDIO_QUEUE: &str = "1024";

impl CaptureSpec {
    /// The spec of `input` in `stream`.
    #[must_use]
    pub fn from_input(stream: &str, input: &CaptureInput) -> Self {
        Self {
            stream: stream.to_owned(),
            input: input.id.clone(),
            video_device: input.video_device.clone(),
            audio_device: input.audio_device.clone(),
            format: input.format,
            width: input.width,
            height: input.height,
            fps: input.fps,
        }
    }

    /// The `-input_format` ffmpeg's V4L2 demuxer takes for `format`, `None` for `auto`.
    #[must_use]
    pub fn input_format(format: CaptureFormat) -> Option<&'static str> {
        match format {
            CaptureFormat::Auto => None,
            CaptureFormat::Yuyv => Some("yuyv422"),
            CaptureFormat::Mjpeg => Some("mjpeg"),
            CaptureFormat::Nv12 => Some("nv12"),
            CaptureFormat::H264 => Some("h264"),
        }
    }

    /// What the command builder is told about this source: the picture it will carry (as far
    /// as the config says), progressive, and not a transport stream with PIDs.
    #[must_use]
    pub fn facts(&self) -> SourceFacts {
        SourceFacts {
            width: self.width,
            height: self.height,
            fps: self.fps.map(|n| Fps { num: n, den: 1 }),
            field_order: FieldOrder::Progressive,
            // H.264 can be decoded on a device; raw and MJPEG frames are decoded in software.
            video_codec: Some(if self.format == CaptureFormat::H264 {
                SourceCodec::H264
            } else {
                SourceCodec::Other
            }),
            capture: Some(self.clone()),
            ..SourceFacts::default()
        }
    }

    /// The global and input options up to the last `-i`: the device input stage of the command.
    ///
    /// Both inputs are stamped from the wall clock (`-use_wallclock_as_timestamps`), so audio
    /// and video share one timeline whatever their drivers do; the audio filter
    /// (`aresample=async=1`) then keeps the samples on it. `hw` (device creation and hardware
    /// decoding, task 13.5) goes in front of the video input, the only one it can apply to.
    #[must_use]
    pub fn input_args(&self, hw: &[String]) -> Vec<String> {
        let mut args: Vec<String> = [
            "-hide_banner",
            "-nostdin",
            "-nostats",
            // `info` prints the negotiated format; the supervisor drops the banner noise.
            "-loglevel",
            "info",
            "-progress",
            "pipe:2",
            "-fflags",
            "+genpts+discardcorrupt",
        ]
        .map(String::from)
        .to_vec();
        args.extend(hw.iter().cloned());
        args.extend(
            [
                "-thread_queue_size",
                VIDEO_QUEUE,
                "-use_wallclock_as_timestamps",
                "1",
                "-f",
                "v4l2",
            ]
            .map(String::from),
        );
        if let Some(format) = Self::input_format(self.format) {
            args.extend(["-input_format".to_owned(), format.to_owned()]);
        }
        if let (Some(w), Some(h)) = (self.width, self.height) {
            args.extend(["-video_size".to_owned(), format!("{w}x{h}")]);
        }
        if let Some(fps) = self.fps {
            args.extend(["-framerate".to_owned(), fps.to_string()]);
        }
        args.extend(["-i".to_owned(), self.video_device.clone()]);
        if let Some(audio) = &self.audio_device {
            args.extend(
                [
                    "-thread_queue_size",
                    AUDIO_QUEUE,
                    "-use_wallclock_as_timestamps",
                    "1",
                    "-f",
                    "alsa",
                    "-i",
                ]
                .map(String::from),
            );
            args.push(audio.clone());
        }
        args
    }

    /// Index of the ffmpeg input that carries the audio.
    pub(crate) const AUDIO_INPUT: usize = 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(format: CaptureFormat, audio: Option<&str>) -> CaptureSpec {
        CaptureSpec {
            stream: "cam".into(),
            input: "usb".into(),
            video_device: "/dev/video0".into(),
            audio_device: audio.map(str::to_owned),
            format,
            width: Some(1280),
            height: Some(720),
            fps: Some(30),
        }
    }

    #[test]
    fn the_input_stage_names_both_devices() {
        let args = spec(CaptureFormat::Mjpeg, Some("hw:1,0")).input_args(&[]);
        let text = args.join(" ");
        assert!(text.contains(
            "-f v4l2 -input_format mjpeg -video_size 1280x720 -framerate 30 -i /dev/video0"
        ));
        assert!(text.ends_with("-f alsa -i hw:1,0"), "{text}");
        assert_eq!(text.matches("-use_wallclock_as_timestamps 1").count(), 2);
    }

    #[test]
    fn without_audio_there_is_one_input() {
        let args = spec(CaptureFormat::Auto, None).input_args(&["-init_hw_device".into()]);
        let text = args.join(" ");
        assert_eq!(text.matches(" -i ").count(), 1, "{text}");
        assert!(!text.contains("-input_format"));
        assert!(text.contains("-init_hw_device -thread_queue_size"));
    }

    #[test]
    fn facts_say_what_the_device_delivers() {
        let facts = spec(CaptureFormat::H264, None).facts();
        assert_eq!(facts.video_codec, Some(SourceCodec::H264));
        assert_eq!(facts.fps, Some(Fps { num: 30, den: 1 }));
        assert_eq!(facts.field_order, FieldOrder::Progressive);
        assert!(facts.tracks.is_none());
        let raw = spec(CaptureFormat::Yuyv, None).facts();
        assert_eq!(raw.video_codec, Some(SourceCodec::Other));
    }
}
