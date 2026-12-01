//! Reading the log of a capture worker (`-loglevel info`): the format the devices negotiated,
//! and which lines are only the banner ffmpeg prints at the start of every run.
//!
//! The format line of an input looks like
//! `Stream #0:0: Video: rawvideo (YUY2 / 0x32595559), yuyv422, 1280x720, 147456 kb/s, 30 fps, 30 tbr, 1000k tbn`
//! under `Input #0, video4linux2,v4l2, from '/dev/video0':`; the same words appear for the
//! output under `Output #0`, so the parser keeps track of the section it is in.

use gammity_core::capture::{CaptureAudio, CaptureVideo};

/// What a line of the log is.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// The negotiated video format of the device input.
    Video(CaptureVideo),
    /// The negotiated audio format of the ALSA input.
    Audio(CaptureAudio),
    /// The start-up banner (inputs, outputs, mapping, encoder settings): neither logged nor
    /// kept.
    Banner,
    /// Anything else: a warning or an error worth keeping.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Section {
    #[default]
    None,
    Input,
    Output,
}

/// A line-by-line reader of the log; remembers the section the lines belong to.
#[derive(Debug, Default)]
pub struct StderrParser {
    section: Section,
}

/// Words that make a bracketed `[codec @ 0x...]` line worth keeping even though it is
/// info-level.
const NOISE_EXCEPTIONS: &[&str] = &[
    "error",
    "corrupt",
    "fail",
    "warn",
    "drop",
    "overrun",
    "underrun",
    "discont",
    "unable",
    "cannot",
    "invalid",
    "no such",
    "busy",
    "denied",
    "timeout",
    "timed out",
    "lost",
    "missed",
];

impl StderrParser {
    /// Classifies one line, updating the section.
    pub fn line(&mut self, line: &str) -> Line {
        let trimmed = line.trim();
        if trimmed.starts_with("Input #") {
            self.section = Section::Input;
            return Line::Banner;
        }
        if trimmed.starts_with("Output #") {
            self.section = Section::Output;
            return Line::Banner;
        }
        if trimmed.starts_with("Stream mapping:") {
            self.section = Section::None;
            return Line::Banner;
        }
        if let Some(rest) = trimmed.strip_prefix("Stream #") {
            if self.section == Section::Input
                && let Some((_, media)) = rest.split_once(": ")
            {
                if let Some(video) = media.strip_prefix("Video: ") {
                    return Line::Video(parse_video(video));
                }
                if let Some(audio) = media.strip_prefix("Audio: ") {
                    return Line::Audio(parse_audio(audio));
                }
            }
            return Line::Banner;
        }
        if trimmed.starts_with("Duration:")
            || trimmed.starts_with("Metadata:")
            || trimmed.starts_with("Side data:")
            || trimmed.starts_with("Press [q]")
            || trimmed.starts_with("encoder ")
            || trimmed.starts_with("encoder:")
            || trimmed.starts_with("major_brand")
            || trimmed.starts_with("cpb:")
            // Indented `key : value` lines under `Metadata:`.
            || (line.starts_with("    ") && line.contains(" : "))
        {
            return Line::Banner;
        }
        // `[libx264 @ 0x55...] using cpu capabilities: ...` and friends.
        if trimmed.starts_with('[') && trimmed.contains(" @ 0x") {
            let lower = trimmed.to_ascii_lowercase();
            if !NOISE_EXCEPTIONS.iter().any(|w| lower.contains(w)) {
                return Line::Banner;
            }
        }
        Line::Other
    }
}

/// Splits `text` at `", "` outside parentheses and brackets.
fn fields(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0_i32;
    let mut start = 0;
    let bytes = text.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        match b {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b',' if depth == 0 && bytes.get(i + 1) == Some(&b' ') => {
                out.push(&text[start..i]);
                start = i + 2;
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// `1280x720` or `1280x720 [SAR 1:1 DAR 16:9]` to `(1280, 720)`.
fn size(field: &str) -> Option<(u32, u32)> {
    let word = field.split_whitespace().next()?;
    let (w, h) = word.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

/// The name of the format as the config knows it.
fn format_name(codec: &str, pix_fmt: Option<&str>) -> String {
    match codec {
        "rawvideo" => match pix_fmt {
            Some("yuyv422") => "yuyv".to_owned(),
            Some(other) => other.to_owned(),
            None => "rawvideo".to_owned(),
        },
        other => other.to_owned(),
    }
}

/// The part after `Video: `.
fn parse_video(text: &str) -> CaptureVideo {
    let parts = fields(text);
    let word = |i: usize| {
        parts
            .get(i)
            .and_then(|p| p.split(['(', ' ']).next())
            .filter(|w| !w.is_empty())
    };
    let codec = word(0).unwrap_or("unknown");
    let (width, height) = parts
        .iter()
        .find_map(|p| size(p))
        .map_or((None, None), |(w, h)| (Some(w), Some(h)));
    let fps = parts
        .iter()
        .find_map(|p| p.trim().strip_suffix(" fps"))
        .or_else(|| parts.iter().find_map(|p| p.trim().strip_suffix(" tbr")))
        .and_then(|n| n.trim().parse::<f64>().ok())
        .filter(|f| f.is_finite());
    CaptureVideo {
        format: format_name(codec, word(1)),
        width,
        height,
        fps,
    }
}

/// The part after `Audio: `.
fn parse_audio(text: &str) -> CaptureAudio {
    let parts = fields(text);
    let sample_rate = parts
        .iter()
        .find_map(|p| p.trim().strip_suffix(" Hz"))
        .and_then(|n| n.trim().parse().ok());
    let channels = parts.iter().find_map(|p| channel_count(p.trim()));
    CaptureAudio {
        sample_rate,
        channels,
    }
}

fn channel_count(word: &str) -> Option<u32> {
    match word {
        "mono" => Some(1),
        "stereo" => Some(2),
        "2.1" => Some(3),
        "quad" => Some(4),
        "5.0" => Some(5),
        "5.1" => Some(6),
        "7.1" => Some(8),
        other => other
            .strip_suffix(" channels")
            .and_then(|n| n.trim().parse().ok()),
    }
}

/// Whether a log line says the device or its node is missing or taken: the input then waits
/// for the device instead of backing off. Returns a short reason.
#[must_use]
pub fn device_problem(line: &str) -> Option<&'static str> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("device or resource busy") {
        Some("busy: another program holds the device")
    } else if lower.contains("no such device") || lower.contains("no such file or directory") {
        Some("the device is not there")
    } else if lower.contains("no such device or address") || lower.contains("input/output error") {
        Some("the device went away")
    } else if lower.contains("cannot open video device") && lower.contains("not found") {
        Some("the device is not there")
    } else {
        None
    }
}

/// Whether a log line says gammity may not open the device: a permission problem that waiting
/// does not fix (`failed`, retried every minute).
#[must_use]
pub fn permission_problem(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("permission denied") || lower.contains("operation not permitted")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = include_str!("../../tests/fixtures/capture/ffmpeg-info-yuyv.txt");
    const MJPEG: &str = include_str!("../../tests/fixtures/capture/ffmpeg-info-mjpeg.txt");

    fn run(text: &str) -> (Vec<Line>, Vec<String>) {
        let mut p = StderrParser::default();
        let mut parsed = Vec::new();
        let mut kept = Vec::new();
        for line in text.lines() {
            let l = p.line(line);
            if l == Line::Other {
                kept.push(line.to_owned());
            }
            parsed.push(l);
        }
        (parsed, kept)
    }

    #[test]
    fn raw_yuyv_and_alsa_are_read_from_the_inputs_only() {
        let (parsed, kept) = run(RAW);
        let video: Vec<_> = parsed
            .iter()
            .filter_map(|l| match l {
                Line::Video(v) => Some(v.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            video,
            vec![CaptureVideo {
                format: "yuyv".into(),
                width: Some(1280),
                height: Some(720),
                fps: Some(30.0)
            }],
            "the output stream line must not count"
        );
        let audio: Vec<_> = parsed
            .iter()
            .filter_map(|l| match l {
                Line::Audio(a) => Some(a.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            audio,
            vec![CaptureAudio {
                sample_rate: Some(48000),
                channels: Some(2)
            }]
        );
        // The only line worth keeping is the warning in the middle.
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].contains("corrupted"), "{kept:?}");
    }

    #[test]
    fn mjpeg_keeps_its_codec_name_and_the_fps_comes_from_the_line() {
        let (parsed, _) = run(MJPEG);
        let video = parsed.iter().find_map(|l| match l {
            Line::Video(v) => Some(v.clone()),
            _ => None,
        });
        assert_eq!(
            video,
            Some(CaptureVideo {
                format: "mjpeg".into(),
                width: Some(1920),
                height: Some(1080),
                fps: Some(25.0)
            })
        );
    }

    #[test]
    fn device_problems_are_told_apart_from_permission_problems() {
        assert_eq!(
            device_problem(
                "[video4linux2,v4l2 @ 0x1] ioctl(VIDIOC_STREAMON): Device or resource busy"
            ),
            Some("busy: another program holds the device")
        );
        assert_eq!(
            device_problem("/dev/video3: No such file or directory"),
            Some("the device is not there")
        );
        assert!(device_problem("[mpegts @ 0x5] Packet corrupt").is_none());
        assert!(permission_problem("/dev/video0: Permission denied"));
        assert!(!permission_problem(
            "/dev/video0: No such file or directory"
        ));
    }

    #[test]
    fn warnings_in_brackets_are_kept_but_encoder_chatter_is_not() {
        let mut p = StderrParser::default();
        assert_eq!(
            p.line("[libx264 @ 0x5581] using cpu capabilities: MMX2 SSE2Fast"),
            Line::Banner
        );
        assert_eq!(
            p.line(
                "[video4linux2,v4l2 @ 0x1] Dequeued v4l2 buffer contains corrupted data (0 bytes)."
            ),
            Line::Other
        );
    }
}
