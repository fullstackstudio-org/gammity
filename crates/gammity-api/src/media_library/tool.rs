//! The ffmpeg jobs of the media library: reading what a file holds, thumbnails, and the
//! conversion of an MP4 to a transport stream. Fixed argument lists, no shell.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

/// Longest a probe or a thumbnail may take.
const QUICK: Duration = Duration::from_secs(60);
/// Longest a conversion may take.
const CONVERT: Duration = Duration::from_secs(900);
/// Most bytes read from stdout (a thumbnail) or stderr.
const OUTPUT_LIMIT: u64 = 8 * 1024 * 1024;
/// Width of a thumbnail.
pub const THUMB_WIDTH: u32 = 320;

/// What `ffmpeg -i` says about a file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    /// Length in seconds.
    pub duration_s: Option<f64>,
    /// Size of the first video stream.
    pub size: Option<(u32, u32)>,
    /// Whether the file has a video stream.
    pub has_video: bool,
    /// The codec of the first video stream, in ffmpeg's name (`h264`, `mpeg2video`).
    pub video_codec: Option<String>,
    /// The codec of the first audio stream, in ffmpeg's name (`aac`, `ac3`, `mp2`).
    pub audio_codec: Option<String>,
}

struct Output {
    stdout: Vec<u8>,
    stderr: String,
    success: bool,
}

async fn run(ffmpeg: &Path, args: &[&str], timeout: Duration) -> Result<Output, String> {
    let mut child = tokio::process::Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let work = async {
        let read_out = async {
            let mut buf = Vec::new();
            if let Some(o) = out.as_mut() {
                let _ = o.take(OUTPUT_LIMIT).read_to_end(&mut buf).await;
            }
            buf
        };
        let read_err = async {
            let mut buf = Vec::new();
            if let Some(e) = err.as_mut() {
                let _ = e.take(OUTPUT_LIMIT).read_to_end(&mut buf).await;
            }
            buf
        };
        let (stdout, stderr) = tokio::join!(read_out, read_err);
        let status = child.wait().await;
        (stdout, stderr, status)
    };
    match tokio::time::timeout(timeout, work).await {
        Ok((stdout, stderr, status)) => Ok(Output {
            stdout,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            success: status.is_ok_and(|s| s.success()),
        }),
        // `kill_on_drop` ends the process with the dropped future.
        Err(_) => Err("ffmpeg took too long".to_owned()),
    }
}

/// The last non-empty line of ffmpeg's stderr.
fn last_line(stderr: &str) -> String {
    stderr
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("ffmpeg failed")
        .trim()
        .to_owned()
}

/// Reads what `file` holds with `ffmpeg -i` (which prints it and then complains that there is
/// no output file; that complaint is the normal end).
pub async fn info(ffmpeg: &Path, file: &Path) -> Result<Info, String> {
    let file = file.to_string_lossy();
    let out = run(ffmpeg, &["-hide_banner", "-nostdin", "-i", &file], QUICK).await?;
    Ok(parse_info(&out.stderr))
}

/// Parses the stderr of `ffmpeg -i`.
#[must_use]
pub fn parse_info(stderr: &str) -> Info {
    let mut info = Info::default();
    for line in stderr.lines() {
        let line = line.trim();
        if info.duration_s.is_none()
            && let Some(rest) = line.strip_prefix("Duration: ")
        {
            info.duration_s = parse_clock(rest.split(',').next().unwrap_or_default());
        }
        if line.starts_with("Stream #")
            && !info.has_video
            && !line.contains("attached pic")
            && let Some(at) = line.find(" Video: ")
        {
            info.has_video = true;
            info.video_codec = codec_after(line, at + " Video: ".len());
            info.size = line[at..].split(',').skip(1).find_map(parse_size);
        }
        if line.starts_with("Stream #")
            && info.audio_codec.is_none()
            && let Some(at) = line.find(" Audio: ")
        {
            info.audio_codec = codec_after(line, at + " Audio: ".len());
        }
    }
    info
}

/// The codec name that starts at byte `from` of a stream line (`h264 (High), yuv420p` gives
/// `h264`).
fn codec_after(line: &str, from: usize) -> Option<String> {
    let name: String = line
        .get(from..)?
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

fn parse_clock(text: &str) -> Option<f64> {
    let mut parts = text.trim().split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s)
}

fn parse_size(segment: &str) -> Option<(u32, u32)> {
    let seg = segment.trim();
    let (w, rest) = seg.split_once('x')?;
    let w: u32 = w.parse().ok()?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let h: u32 = digits.parse().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

/// A JPEG thumbnail of `file`: the picture itself, or a frame of a video (about a second in,
/// or the first frame of a shorter clip).
pub async fn thumbnail(ffmpeg: &Path, file: &Path, video: bool) -> Result<Vec<u8>, String> {
    let path = file.to_string_lossy();
    let scale = format!("scale={THUMB_WIDTH}:-2");
    let attempts: &[Option<&str>] = if video { &[Some("1"), None] } else { &[None] };
    let mut failure = String::from("no picture");
    for seek in attempts {
        let mut args = vec!["-nostdin", "-v", "error"];
        if let Some(s) = seek {
            args.extend(["-ss", s]);
        }
        args.extend([
            "-i",
            &path,
            "-frames:v",
            "1",
            "-vf",
            &scale,
            "-q:v",
            "5",
            "-f",
            "image2pipe",
            "-c:v",
            "mjpeg",
            "pipe:1",
        ]);
        match run(ffmpeg, &args, QUICK).await {
            Ok(o) if o.success && o.stdout.starts_with(&[0xFF, 0xD8]) => return Ok(o.stdout),
            Ok(o) => failure = last_line(&o.stderr),
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

/// Copies the video and the first audio track of the MP4 `src` into a transport stream `dst`
/// (no re-encoding).
pub async fn mp4_to_ts(ffmpeg: &Path, src: &Path, dst: &Path) -> Result<(), String> {
    let (src, dst) = (src.to_string_lossy(), dst.to_string_lossy());
    let out = run(
        ffmpeg,
        &[
            "-nostdin", "-v", "error", "-y", "-i", &src, "-map", "0:v:0", "-map", "0:a:0?", "-c",
            "copy", "-f", "mpegts", &dst,
        ],
        CONVERT,
    )
    .await?;
    if out.success {
        Ok(())
    } else {
        Err(last_line(&out.stderr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ffmpeg_info() {
        let text = "Input #0, mov,mp4, from 'a.mp4':\n  Duration: 00:01:02.50, start: 0.000000, bitrate: 1200 kb/s\n  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 1920x1080 [SAR 1:1 DAR 16:9], 1100 kb/s, 25 fps\n  Stream #0:1[0x2](und): Audio: aac (LC), 48000 Hz, stereo\n";
        let info = parse_info(text);
        assert_eq!(info.duration_s, Some(62.5));
        assert_eq!(info.size, Some((1920, 1080)));
        assert!(info.has_video);
        assert_eq!(info.video_codec.as_deref(), Some("h264"));
        assert_eq!(info.audio_codec.as_deref(), Some("aac"));
        let audio = parse_info("  Duration: N/A\n  Stream #0:0: Audio: mp2, 48000 Hz\n");
        assert!(!audio.has_video);
        assert_eq!(audio.duration_s, None);
        assert_eq!(audio.audio_codec.as_deref(), Some("mp2"));
        assert_eq!(audio.video_codec, None);
    }
}
