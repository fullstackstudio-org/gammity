//! Variants of library files: a picture converted or resized, a video transcoded or resized,
//! made by ffmpeg in the background. See `docs/media-library.md#variants`.
//!
//! A variant is a library file of its own (same id shape, same storage) with a `parent` (the
//! original), a `source` (the file it was made from) and a `recipe`. While it is made its record
//! says `processing` and there is no data file yet; ffmpeg writes to a dot file in the library
//! directory (never listed), which is renamed into place when it is checked.
//!
//! [`Jobs`] runs the work: one picture and one video at a time (each kind has its own slot, so
//! a picture never waits behind a long transcode), at most [`MAX_ACTIVE`] waiting or running.
//! A job ends with the shutdown token (ffmpeg is killed, the temporary file removed); its record
//! stays `processing` and is turned into `failed` / `interrupted` the next time it is read by a
//! process that does not run it ([`Jobs::is_active`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::{LIBRARY, Library, MAX_PICTURE_BYTES, Meta, sniff, tool};
use crate::dto::{
    MediaFit, MediaKind, MediaRecipe, MediaStatus, PictureFormat, PictureRecipe,
    PictureToVideoRecipe, PictureVideoAudio, PictureVideoCodec, VariantAudioCodec,
    VariantVideoCodec, VideoRecipe, VideoToPictureRecipe,
};

/// Smallest width or height.
pub const MIN_SIZE: u32 = 16;
/// Largest width or height.
pub const MAX_SIZE: u32 = 7680;
/// Most variants waiting or being made at the same time.
pub const MAX_ACTIVE: usize = 16;
/// The error of a variant whose job ended because gammity stopped.
pub const INTERRUPTED: &str = "interrupted";
/// Longest a picture may take.
const PICTURE_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest a video may take.
const VIDEO_TIMEOUT: Duration = Duration::from_secs(6 * 3600);
/// Most bytes of ffmpeg's stderr kept for an error message.
const STDERR_LIMIT: u64 = 64 * 1024;
/// AAC bit rate when the recipe has none.
pub const DEFAULT_AAC_KBPS: u32 = 128;
/// Bit rate of the silent AAC track of a video made of a picture.
const SILENCE_AAC_KBPS: u32 = 64;
/// Frame rate of a video made of a picture when the recipe has none.
pub const DEFAULT_PICTURE_FPS: f64 = 25.0;
/// Longest a video made of a picture may be, in seconds.
pub const MAX_CLIP_SECONDS: u32 = 3600;
/// Latest position of the frame of a video made of a picture, in seconds.
pub const MAX_FRAME_AT_SECONDS: f64 = 86_400.0;

fn check_fps(fps: Option<f64>) -> Result<(), String> {
    if let Some(fps) = fps
        && !(fps.is_finite() && (1.0..=120.0).contains(&fps))
    {
        return Err("fps must be 1 to 120".to_owned());
    }
    Ok(())
}

fn check_video_bitrate(kbps: Option<u32>) -> Result<(), String> {
    if let Some(b) = kbps
        && !(100..=50_000).contains(&b)
    {
        return Err("video_bitrate_kbps must be 100 to 50000".to_owned());
    }
    Ok(())
}

fn check_picture_options(
    format: PictureFormat,
    width: Option<u32>,
    height: Option<u32>,
    quality: Option<u8>,
) -> Result<(), String> {
    check_size("width", width, false)?;
    check_size("height", height, false)?;
    if let Some(q) = quality {
        if format != PictureFormat::Jpeg {
            return Err("quality is for jpeg only".to_owned());
        }
        if !(1..=100).contains(&q) {
            return Err("quality must be 1 to 100".to_owned());
        }
    }
    Ok(())
}

fn check_size(name: &str, value: Option<u32>, even: bool) -> Result<(), String> {
    let Some(v) = value else { return Ok(()) };
    if !(MIN_SIZE..=MAX_SIZE).contains(&v) {
        return Err(format!("{name} must be {MIN_SIZE} to {MAX_SIZE} pixels"));
    }
    if even && v % 2 != 0 {
        return Err(format!("{name} of a video must be an even number"));
    }
    Ok(())
}

/// Checks `recipe` against the kind of its source and returns it in its normal form (so two
/// recipes that make the same file compare equal): `fit` only counts when both sizes are given,
/// and AAC has its bit rate filled in.
pub fn normalize(recipe: &MediaRecipe, source: MediaKind) -> Result<MediaRecipe, String> {
    match recipe {
        MediaRecipe::Picture(p) => {
            if source != MediaKind::Picture {
                return Err("a picture recipe needs a picture".to_owned());
            }
            check_picture_options(p.format, p.width, p.height, p.quality)?;
            let mut out = p.clone();
            if p.width.is_none() || p.height.is_none() {
                out.fit = MediaFit::default();
            }
            Ok(MediaRecipe::Picture(out))
        }
        MediaRecipe::Video(v) => {
            if source != MediaKind::Video {
                return Err("a video recipe needs a video".to_owned());
            }
            check_size("width", v.width, true)?;
            check_size("height", v.height, true)?;
            check_fps(v.fps)?;
            check_video_bitrate(v.video_bitrate_kbps)?;
            if v.video == VariantVideoCodec::Copy
                && (v.width.is_some()
                    || v.height.is_some()
                    || v.fps.is_some()
                    || v.video_bitrate_kbps.is_some())
            {
                return Err(
                    "width, height, fps and video_bitrate_kbps need video h264 or hevc (copy keeps the video as it is)"
                        .to_owned(),
                );
            }
            if let Some(b) = v.audio_bitrate_kbps {
                if v.audio != VariantAudioCodec::Aac {
                    return Err("audio_bitrate_kbps needs audio aac".to_owned());
                }
                if !(32..=512).contains(&b) {
                    return Err("audio_bitrate_kbps must be 32 to 512".to_owned());
                }
            }
            let mut out = v.clone();
            if v.width.is_none() || v.height.is_none() {
                out.fit = MediaFit::default();
            }
            if v.audio == VariantAudioCodec::Aac && v.audio_bitrate_kbps.is_none() {
                out.audio_bitrate_kbps = Some(DEFAULT_AAC_KBPS);
            }
            Ok(MediaRecipe::Video(out))
        }
        MediaRecipe::PictureToVideo(v) => {
            if source != MediaKind::Picture {
                return Err("a picture_to_video recipe needs a picture".to_owned());
            }
            if !(1..=MAX_CLIP_SECONDS).contains(&v.duration_s) {
                return Err(format!("duration_s must be 1 to {MAX_CLIP_SECONDS}"));
            }
            check_size("width", v.width, true)?;
            check_size("height", v.height, true)?;
            check_fps(v.fps)?;
            check_video_bitrate(v.video_bitrate_kbps)?;
            let mut out = v.clone();
            if v.width.is_none() || v.height.is_none() {
                out.fit = MediaFit::default();
            }
            if v.fps.is_none() {
                out.fps = Some(DEFAULT_PICTURE_FPS);
            }
            Ok(MediaRecipe::PictureToVideo(out))
        }
        MediaRecipe::VideoToPicture(p) => {
            if source != MediaKind::Video {
                return Err("a video_to_picture recipe needs a video".to_owned());
            }
            if !(p.at_s.is_finite() && (0.0..=MAX_FRAME_AT_SECONDS).contains(&p.at_s)) {
                return Err(format!("at_s must be 0 to {MAX_FRAME_AT_SECONDS}"));
            }
            check_picture_options(p.format, p.width, p.height, p.quality)?;
            let mut out = p.clone();
            if p.width.is_none() || p.height.is_none() {
                out.fit = MediaFit::default();
            }
            Ok(MediaRecipe::VideoToPicture(out))
        }
    }
}

/// The kind, stored format and extension of what `recipe` makes.
#[must_use]
pub fn output_of(recipe: &MediaRecipe) -> (MediaKind, &'static str, &'static str) {
    match recipe {
        MediaRecipe::Picture(p) => match p.format {
            PictureFormat::Png => (MediaKind::Picture, "png", "png"),
            PictureFormat::Jpeg => (MediaKind::Picture, "jpeg", "jpg"),
        },
        MediaRecipe::Video(_) | MediaRecipe::PictureToVideo(_) => (MediaKind::Video, "ts", "ts"),
        MediaRecipe::VideoToPicture(p) => match p.format {
            PictureFormat::Png => (MediaKind::Picture, "png", "png"),
            PictureFormat::Jpeg => (MediaKind::Picture, "jpeg", "jpg"),
        },
    }
}

fn size_text(w: Option<u32>, h: Option<u32>) -> Option<String> {
    match (w, h) {
        (Some(w), Some(h)) => Some(format!("{w}x{h}")),
        (Some(w), None) => Some(format!("{w} wide")),
        (None, Some(h)) => Some(format!("{h}p")),
        (None, None) => None,
    }
}

/// A short description of a recipe for a default name: `1280x720 JPEG`,
/// `H.264 1280x720 2500 kb/s, AAC`.
#[must_use]
pub fn summary(recipe: &MediaRecipe) -> String {
    match recipe {
        MediaRecipe::Picture(p) => {
            let format = match p.format {
                PictureFormat::Png => "PNG",
                PictureFormat::Jpeg => "JPEG",
            };
            match size_text(p.width, p.height) {
                Some(s) => format!("{s} {format}"),
                None => format.to_owned(),
            }
        }
        MediaRecipe::PictureToVideo(v) => {
            let mut parts = vec![
                format!("{} s", v.duration_s),
                match v.video {
                    PictureVideoCodec::H264 => "H.264",
                    PictureVideoCodec::Hevc => "H.265",
                }
                .to_owned(),
            ];
            if let Some(s) = size_text(v.width, v.height) {
                parts.push(s);
            }
            if let Some(fps) = v
                .fps
                .filter(|f| (*f - DEFAULT_PICTURE_FPS).abs() > f64::EPSILON)
            {
                parts.push(format!("{fps} fps"));
            }
            if let Some(b) = v.video_bitrate_kbps {
                parts.push(format!("{b} kb/s"));
            }
            let audio = match v.audio {
                PictureVideoAudio::Silence => "silent AAC",
                PictureVideoAudio::None => "no audio",
            };
            format!("{}, {audio}", parts.join(" "))
        }
        MediaRecipe::VideoToPicture(p) => {
            let format = match p.format {
                PictureFormat::Png => "PNG",
                PictureFormat::Jpeg => "JPEG",
            };
            let mut text = format!("frame at {} s, ", p.at_s);
            if let Some(s) = size_text(p.width, p.height) {
                text.push_str(&s);
                text.push(' ');
            }
            text.push_str(format);
            text
        }
        MediaRecipe::Video(v) => {
            let mut parts = vec![
                match v.video {
                    VariantVideoCodec::Copy => "video copied",
                    VariantVideoCodec::H264 => "H.264",
                    VariantVideoCodec::Hevc => "H.265",
                }
                .to_owned(),
            ];
            if let Some(s) = size_text(v.width, v.height) {
                parts.push(s);
            }
            if let Some(fps) = v.fps {
                parts.push(format!("{fps} fps"));
            }
            if let Some(b) = v.video_bitrate_kbps {
                parts.push(format!("{b} kb/s"));
            }
            let video = parts.join(" ");
            let audio = match v.audio {
                VariantAudioCodec::Copy => "audio copied",
                VariantAudioCodec::Aac => "AAC",
                VariantAudioCodec::None => "no audio",
            };
            format!("{video}, {audio}")
        }
    }
}

/// The scale (and pad or crop) filter for a target size. `even` keeps a computed side even
/// (video in 4:2:0).
fn fit_filter(w: Option<u32>, h: Option<u32>, fit: MediaFit, even: bool) -> Option<String> {
    let keep = if even { "-2" } else { "-1" };
    match (w, h) {
        (None, None) => None,
        (Some(w), None) => Some(format!("scale={w}:{keep}")),
        (None, Some(h)) => Some(format!("scale={keep}:{h}")),
        (Some(w), Some(h)) => Some(match fit {
            MediaFit::Contain => format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease{},pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black",
                if even { ":force_divisible_by=2" } else { "" }
            ),
            MediaFit::Cover => {
                format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}")
            }
            MediaFit::Stretch => format!("scale={w}:{h}"),
        }),
    }
}

/// The ffmpeg `-q:v` of the MJPEG encoder (2 best .. 31 smallest) for a quality of 1 to 100.
#[must_use]
pub fn jpeg_qscale(quality: u8) -> u32 {
    let q = u32::from(quality.clamp(1, 100));
    31 - ((q - 1) * 29 + 49) / 99
}

/// The arguments that make a picture variant of `src` in `dst`.
#[must_use]
pub fn picture_args(recipe: &PictureRecipe, src: &Path, dst: &Path) -> Vec<String> {
    still_args(
        recipe.format,
        (recipe.width, recipe.height, recipe.fit),
        recipe.quality,
        None,
        src,
        dst,
    )
}

/// The arguments that make a picture of the frame at `recipe.at_s` of the video `src` in `dst`.
#[must_use]
pub fn frame_args(recipe: &VideoToPictureRecipe, src: &Path, dst: &Path) -> Vec<String> {
    still_args(
        recipe.format,
        (recipe.width, recipe.height, recipe.fit),
        recipe.quality,
        Some(recipe.at_s),
        src,
        dst,
    )
}

/// One picture of `src` (at `seek` seconds when `src` is a video).
fn still_args(
    format: PictureFormat,
    (width, height, fit): (Option<u32>, Option<u32>, MediaFit),
    quality: Option<u8>,
    seek: Option<f64>,
    src: &Path,
    dst: &Path,
) -> Vec<String> {
    let mut args: Vec<String> = ["-nostdin", "-v", "error", "-y"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    if let Some(at) = seek.filter(|at| *at > 0.0) {
        args.extend(["-ss".to_owned(), at.to_string()]);
    }
    args.extend(["-i".to_owned(), src.to_string_lossy().into_owned()]);
    if seek.is_some() {
        args.extend(["-map", "0:v:0"].map(str::to_owned));
    }
    args.extend(["-frames:v".to_owned(), "1".to_owned()]);
    let mut filters: Vec<String> = Vec::new();
    if let Some(f) = fit_filter(width, height, fit, false) {
        filters.push(f);
    }
    match format {
        PictureFormat::Png => {
            if !filters.is_empty() {
                filters.push("setsar=1".to_owned());
            }
        }
        PictureFormat::Jpeg => {
            // JPEG has no alpha: transparent parts become black, not undefined.
            filters.push("format=yuvj444p".to_owned());
            filters.push("setsar=1".to_owned());
        }
    }
    if !filters.is_empty() {
        args.extend(["-vf".to_owned(), filters.join(",")]);
    }
    match format {
        PictureFormat::Png => args.extend(["-c:v".to_owned(), "png".to_owned()]),
        PictureFormat::Jpeg => {
            args.extend(["-c:v".to_owned(), "mjpeg".to_owned()]);
            if let Some(q) = quality {
                args.extend(["-q:v".to_owned(), jpeg_qscale(q).to_string()]);
            }
        }
    }
    args.extend(["-f", "image2", "-update", "1"].map(str::to_owned));
    args.push(dst.to_string_lossy().into_owned());
    args
}

/// The arguments that make a video variant of `src` in `dst` (an MPEG transport stream of at
/// most `max_bytes`), with progress on stdout (`-progress pipe:1`).
#[must_use]
pub fn video_args(recipe: &VideoRecipe, src: &Path, dst: &Path, max_bytes: u64) -> Vec<String> {
    let s = str::to_owned;
    let mut args: Vec<String> = [
        "-nostdin",
        "-v",
        "error",
        "-nostats",
        "-progress",
        "pipe:1",
        "-y",
        "-i",
    ]
    .map(s)
    .to_vec();
    args.push(src.to_string_lossy().into_owned());
    args.extend(["-map", "0:v:0"].map(s));
    if recipe.audio != VariantAudioCodec::None {
        args.extend(["-map", "0:a:0?"].map(s));
    }
    match recipe.video {
        VariantVideoCodec::Copy => args.extend(["-c:v", "copy"].map(s)),
        codec => {
            let mut filters: Vec<String> = Vec::new();
            if let Some(f) = fit_filter(recipe.width, recipe.height, recipe.fit, true) {
                filters.push(f);
            }
            if let Some(fps) = recipe.fps {
                filters.push(format!("fps={fps}"));
            }
            filters.push("setsar=1".to_owned());
            filters.push("format=yuv420p".to_owned());
            args.extend(["-vf".to_owned(), filters.join(",")]);
            match codec {
                VariantVideoCodec::Hevc => args.extend(
                    [
                        "-c:v",
                        "libx265",
                        "-preset",
                        "veryfast",
                        "-x265-params",
                        "log-level=error",
                    ]
                    .map(s),
                ),
                _ => args.extend(["-c:v", "libx264", "-preset", "veryfast"].map(s)),
            }
            match recipe.video_bitrate_kbps {
                Some(b) => args.extend([
                    s("-b:v"),
                    format!("{b}k"),
                    s("-maxrate"),
                    format!("{b}k"),
                    s("-bufsize"),
                    format!("{}k", u64::from(b) * 2),
                ]),
                None => args.extend([
                    s("-crf"),
                    s(if codec == VariantVideoCodec::Hevc {
                        "28"
                    } else {
                        "23"
                    }),
                ]),
            }
            // A keyframe every 2 s: a clip can be looped, switched to and segmented.
            args.extend(["-force_key_frames", "expr:gte(t,n_forced*2)"].map(s));
        }
    }
    match recipe.audio {
        VariantAudioCodec::Copy => args.extend(["-c:a", "copy"].map(s)),
        VariantAudioCodec::Aac => args.extend([
            s("-c:a"),
            s("aac"),
            s("-ac"),
            s("2"),
            s("-b:a"),
            format!("{}k", recipe.audio_bitrate_kbps.unwrap_or(DEFAULT_AAC_KBPS)),
        ]),
        VariantAudioCodec::None => args.push(s("-an")),
    }
    args.extend([s("-fs"), max_bytes.to_string(), s("-f"), s("mpegts")]);
    args.push(dst.to_string_lossy().into_owned());
    args
}

/// The arguments that make a video of the picture `src` in `dst`: the picture looped for
/// `duration_s`, a silent AAC track unless `audio` is none, a keyframe every 2 s, an MPEG
/// transport stream of at most `max_bytes`, with progress on stdout.
#[must_use]
pub fn picture_video_args(
    recipe: &PictureToVideoRecipe,
    src: &Path,
    dst: &Path,
    max_bytes: u64,
) -> Vec<String> {
    let s = str::to_owned;
    let fps = recipe.fps.unwrap_or(DEFAULT_PICTURE_FPS);
    let mut args: Vec<String> = [
        "-nostdin",
        "-v",
        "error",
        "-nostats",
        "-progress",
        "pipe:1",
        "-y",
        "-loop",
        "1",
        "-framerate",
    ]
    .map(s)
    .to_vec();
    args.push(fps.to_string());
    args.extend([s("-i"), src.to_string_lossy().into_owned()]);
    if recipe.audio == PictureVideoAudio::Silence {
        args.extend(
            [
                "-f",
                "lavfi",
                "-i",
                "anullsrc=channel_layout=stereo:sample_rate=48000",
            ]
            .map(s),
        );
    }
    args.extend(["-map", "0:v:0"].map(s));
    if recipe.audio == PictureVideoAudio::Silence {
        args.extend(["-map", "1:a:0"].map(s));
    }
    let mut filters: Vec<String> = Vec::new();
    match fit_filter(recipe.width, recipe.height, recipe.fit, true) {
        Some(f) => filters.push(f),
        // The size of the picture, rounded down to even (4:2:0).
        None => filters.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".to_owned()),
    }
    filters.push(format!("fps={fps}"));
    filters.push("setsar=1".to_owned());
    filters.push("format=yuv420p".to_owned());
    args.extend([s("-vf"), filters.join(",")]);
    match recipe.video {
        PictureVideoCodec::Hevc => args.extend(
            [
                "-c:v",
                "libx265",
                "-preset",
                "veryfast",
                "-x265-params",
                "log-level=error",
            ]
            .map(s),
        ),
        PictureVideoCodec::H264 => {
            args.extend(
                [
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-tune",
                    "stillimage",
                ]
                .map(s),
            );
        }
    }
    match recipe.video_bitrate_kbps {
        Some(b) => args.extend([
            s("-b:v"),
            format!("{b}k"),
            s("-maxrate"),
            format!("{b}k"),
            s("-bufsize"),
            format!("{}k", u64::from(b) * 2),
        ]),
        None => args.extend([
            s("-crf"),
            s(if recipe.video == PictureVideoCodec::Hevc {
                "28"
            } else {
                "23"
            }),
        ]),
    }
    // A keyframe every 2 s (and at the start): the clip loops, can be switched to and segmented.
    args.extend(["-force_key_frames", "expr:gte(t,n_forced*2)"].map(s));
    match recipe.audio {
        PictureVideoAudio::Silence => args.extend([
            s("-c:a"),
            s("aac"),
            s("-ac"),
            s("2"),
            s("-ar"),
            s("48000"),
            s("-b:a"),
            format!("{SILENCE_AAC_KBPS}k"),
        ]),
        PictureVideoAudio::None => args.push(s("-an")),
    }
    args.extend([
        s("-t"),
        recipe.duration_s.to_string(),
        s("-fs"),
        max_bytes.to_string(),
        s("-f"),
        s("mpegts"),
    ]);
    args.push(dst.to_string_lossy().into_owned());
    args
}

/// The position in seconds from a line of `-progress` output (`out_time_us=` or the older,
/// equally microsecond `out_time_ms=`).
#[must_use]
pub fn progress_seconds(line: &str) -> Option<f64> {
    let line = line.trim();
    let value = line
        .strip_prefix("out_time_us=")
        .or_else(|| line.strip_prefix("out_time_ms="))?;
    let us: i64 = value.trim().parse().ok()?;
    #[allow(clippy::cast_precision_loss, reason = "a position in seconds")]
    (us >= 0).then(|| us as f64 / 1_000_000.0)
}

/// Bytes a variant may need on disk, for the free space check before it starts.
#[must_use]
pub fn estimate_bytes(recipe: &MediaRecipe, source_bytes: u64, duration_s: Option<f64>) -> u64 {
    match recipe {
        MediaRecipe::Picture(_) | MediaRecipe::VideoToPicture(_) => MAX_PICTURE_BYTES,
        MediaRecipe::PictureToVideo(v) => {
            // A still picture needs little, but the estimate stays generous.
            let kbps = u64::from(v.video_bitrate_kbps.unwrap_or(2000))
                + match v.audio {
                    PictureVideoAudio::Silence => u64::from(SILENCE_AAC_KBPS),
                    PictureVideoAudio::None => 0,
                };
            (kbps * 1000 / 8 * u64::from(v.duration_s) * 12 / 10).max(1024 * 1024)
        }
        MediaRecipe::Video(v) => {
            if let (Some(vb), Some(d)) = (v.video_bitrate_kbps, duration_s) {
                let ab = match v.audio {
                    VariantAudioCodec::None => 0,
                    VariantAudioCodec::Aac => v.audio_bitrate_kbps.unwrap_or(DEFAULT_AAC_KBPS),
                    VariantAudioCodec::Copy => 384,
                };
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "an estimate in bytes"
                )]
                let bytes = (f64::from(vb + ab) * 1000.0 / 8.0 * d * 1.2) as u64;
                bytes.max(1024 * 1024)
            } else if v.video == VariantVideoCodec::Copy {
                source_bytes
            } else {
                source_bytes.saturating_mul(2)
            }
        }
    }
}

// ---- jobs ------------------------------------------------------------------------------

#[derive(Debug)]
struct Active {
    progress: Option<f64>,
    cancel: CancellationToken,
}

/// The variant jobs of one API state.
#[derive(Debug)]
pub struct Jobs {
    active: Mutex<HashMap<String, Active>>,
    picture_slot: Semaphore,
    video_slot: Semaphore,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            picture_slot: Semaphore::new(1),
            video_slot: Semaphore::new(1),
        }
    }
}

/// What a job needs.
#[derive(Debug, Clone)]
pub struct Job {
    /// The library.
    pub library: Library,
    /// The ffmpeg executable.
    pub ffmpeg: PathBuf,
    /// The file the variant is made from.
    pub src: PathBuf,
    /// The record of the variant (`processing`).
    pub meta: Meta,
    /// Largest output (`settings.media.max_video_mb` for a video).
    pub max_bytes: u64,
    /// The length of the source, for the progress of a video.
    pub duration_s: Option<f64>,
}

enum Ending {
    Done(Box<Meta>, Option<Vec<u8>>),
    Failed(String),
    Cancelled,
}

impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Active>> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether this process waits for or runs the job of `id`.
    #[must_use]
    pub fn is_active(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    /// How far the job of `id` is (0 to 1), when it runs and that is known.
    #[must_use]
    pub fn progress(&self, id: &str) -> Option<f64> {
        self.lock().get(id).and_then(|a| a.progress)
    }

    /// Stops the job of `id` (a delete): ffmpeg is killed and the record left alone.
    pub fn cancel(&self, id: &str) {
        if let Some(a) = self.lock().get(id) {
            a.cancel.cancel();
        }
    }

    /// Takes a place for the job of `id`. `None` when [`MAX_ACTIVE`] jobs wait or run, or the
    /// id has a job already.
    #[must_use]
    pub fn register(&self, id: &str, shutdown: &CancellationToken) -> Option<CancellationToken> {
        let mut active = self.lock();
        if active.len() >= MAX_ACTIVE || active.contains_key(id) {
            return None;
        }
        let token = shutdown.child_token();
        active.insert(
            id.to_owned(),
            Active {
                progress: None,
                cancel: token.clone(),
            },
        );
        Some(token)
    }

    fn set_progress(&self, id: &str, p: f64) {
        if let Some(a) = self.lock().get_mut(id) {
            a.progress = Some(p.clamp(0.0, 1.0));
        }
    }

    /// Gives up the place of `id` (a job that could not be started).
    pub fn release(&self, id: &str) {
        self.lock().remove(id);
    }

    /// Runs `job` in the background; `token` comes from [`Jobs::register`].
    pub fn spawn(self: &Arc<Self>, job: Job, token: CancellationToken) {
        let jobs = Arc::clone(self);
        tokio::spawn(async move { jobs.run(job, token).await });
    }

    async fn run(self: Arc<Self>, job: Job, token: CancellationToken) {
        let id = job.meta.id.clone();
        let temp = temp_path(&job.library, &job.meta);
        let ending = tokio::select! {
            e = self.work(&job, &temp) => e,
            () = token.cancelled() => Ending::Cancelled,
        };
        let _one_at_a_time = LIBRARY.lock().await;
        match ending {
            Ending::Done(meta, thumb) => {
                if job.library.get(&id).await.is_some() {
                    let target = job.library.data_path(&meta);
                    let placed = async {
                        tokio::fs::rename(&temp, &target).await?;
                        if let Some(t) = &thumb {
                            let _ = tokio::fs::write(job.library.thumb_path(&id), t).await;
                        }
                        job.library.save_meta(&meta).await
                    }
                    .await;
                    if let Err(e) = placed {
                        tracing::error!("media library: variant {id}: {e}");
                        let _ = tokio::fs::remove_file(&target).await;
                        fail(&job, &format!("the file could not be stored: {e}")).await;
                    }
                }
            }
            Ending::Failed(message) => {
                tracing::warn!("media library: variant {id} failed: {message}");
                if job.library.get(&id).await.is_some() {
                    fail(&job, &message).await;
                }
            }
            // A delete removed the record; at a shutdown it stays `processing` and is read as
            // interrupted later.
            Ending::Cancelled => {}
        }
        let _ = tokio::fs::remove_file(&temp).await;
        self.release(&id);
    }

    async fn work(&self, job: &Job, temp: &Path) -> Ending {
        let Some(recipe) = job.meta.recipe.clone() else {
            return Ending::Failed("the variant has no recipe".to_owned());
        };
        let slot = match recipe {
            MediaRecipe::Picture(_) | MediaRecipe::VideoToPicture(_) => &self.picture_slot,
            MediaRecipe::Video(_) | MediaRecipe::PictureToVideo(_) => &self.video_slot,
        };
        let Ok(_permit) = slot.acquire().await else {
            return Ending::Cancelled;
        };
        let id = job.meta.id.clone();
        self.set_progress(&id, 0.0);
        let (args, timeout) = match &recipe {
            MediaRecipe::Picture(p) => (picture_args(p, &job.src, temp), PICTURE_TIMEOUT),
            MediaRecipe::VideoToPicture(p) => (frame_args(p, &job.src, temp), PICTURE_TIMEOUT),
            MediaRecipe::Video(v) => (video_args(v, &job.src, temp, job.max_bytes), VIDEO_TIMEOUT),
            MediaRecipe::PictureToVideo(v) => (
                picture_video_args(v, &job.src, temp, job.max_bytes),
                VIDEO_TIMEOUT,
            ),
        };
        let duration = job.duration_s.filter(|d| *d > 0.0);
        let progress = |seconds: f64| {
            if let Some(d) = duration {
                self.set_progress(&id, seconds / d);
            }
        };
        if let Err(m) = run_ffmpeg(&job.ffmpeg, &args, timeout, progress).await {
            return Ending::Failed(m);
        }
        match check(job, &recipe, temp).await {
            Ok(meta) => {
                let thumb = tool::thumbnail(&job.ffmpeg, temp, meta.kind == MediaKind::Video)
                    .await
                    .ok();
                Ending::Done(Box::new(meta), thumb)
            }
            Err(m) => Ending::Failed(m),
        }
    }
}

/// The dot file a job writes (never listed; removed when the job ends).
#[must_use]
pub fn temp_path(library: &Library, meta: &Meta) -> PathBuf {
    library
        .dir()
        .join(format!(".variant-{}.{}", meta.id, meta.ext))
}

async fn fail(job: &Job, message: &str) {
    let mut meta = job.meta.clone();
    meta.status = MediaStatus::Failed;
    meta.error = Some(message.to_owned());
    if let Err(e) = job.library.save_meta(&meta).await {
        tracing::error!("media library: variant {}: {e}", meta.id);
    }
}

/// Checks what ffmpeg made and returns the finished record.
async fn check(job: &Job, recipe: &MediaRecipe, temp: &Path) -> Result<Meta, String> {
    let size = tokio::fs::metadata(temp)
        .await
        .map_err(|e| format!("ffmpeg made no file: {e}"))?
        .len();
    let mut meta = job.meta.clone();
    meta.status = MediaStatus::Ready;
    meta.error = None;
    let mut head = Vec::new();
    tokio::fs::File::open(temp)
        .await
        .map_err(|e| e.to_string())?
        .take(512 * 1024)
        .read_to_end(&mut head)
        .await
        .map_err(|e| e.to_string())?;
    match recipe {
        MediaRecipe::Picture(_) | MediaRecipe::VideoToPicture(_) => {
            if size > MAX_PICTURE_BYTES {
                return Err(format!(
                    "the picture is larger than {} MiB",
                    MAX_PICTURE_BYTES / (1024 * 1024)
                ));
            }
            let want = match recipe {
                MediaRecipe::Picture(PictureRecipe {
                    format: PictureFormat::Jpeg,
                    ..
                })
                | MediaRecipe::VideoToPicture(VideoToPictureRecipe {
                    format: PictureFormat::Jpeg,
                    ..
                }) => sniff::Format::Jpeg,
                _ => sniff::Format::Png,
            };
            if sniff::sniff(&head) != Some(want) {
                return Err("ffmpeg did not make the expected picture".to_owned());
            }
            let (w, h) = sniff::picture_size(want, &head)
                .ok_or_else(|| "the size of the picture cannot be read".to_owned())?;
            meta.width = Some(w);
            meta.height = Some(h);
        }
        MediaRecipe::Video(_) | MediaRecipe::PictureToVideo(_) => {
            if size >= job.max_bytes {
                return Err(format!(
                    "the video is larger than settings.media.max_video_mb ({} MiB)",
                    job.max_bytes / (1024 * 1024)
                ));
            }
            if !sniff::ts_looks_valid(&head) {
                return Err("ffmpeg did not make a transport stream".to_owned());
            }
            let info = tool::info(&job.ffmpeg, temp).await?;
            if !info.has_video {
                return Err("the result has no video stream".to_owned());
            }
            meta.duration_s = info.duration_s;
            meta.video_codec = info.video_codec;
            meta.audio_codec = info.audio_codec;
            meta.width = info.size.map(|s| s.0);
            meta.height = info.size.map(|s| s.1);
        }
    }
    Ok(meta)
}

/// Runs ffmpeg with `args`, handing every position of `-progress` output to `on_progress`.
/// The process is killed when the future is dropped.
async fn run_ffmpeg(
    ffmpeg: &Path,
    args: &[String],
    timeout: Duration,
    mut on_progress: impl FnMut(f64),
) -> Result<(), String> {
    let mut child = tokio::process::Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let work = async {
        let read_out = async {
            if let Some(out) = stdout {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(s) = progress_seconds(&line) {
                        on_progress(s);
                    }
                }
            }
        };
        let read_err = async {
            let mut buf = Vec::new();
            if let Some(err) = stderr {
                let mut limited = err.take(STDERR_LIMIT);
                let _ = limited.read_to_end(&mut buf).await;
                // Keep draining so ffmpeg never blocks on a full pipe.
                let mut rest = limited.into_inner();
                let _ = tokio::io::copy(&mut rest, &mut tokio::io::sink()).await;
            }
            buf
        };
        let ((), err) = tokio::join!(read_out, read_err);
        (child.wait().await, err)
    };
    match tokio::time::timeout(timeout, work).await {
        Ok((Ok(status), _)) if status.success() => Ok(()),
        Ok((_, err)) => {
            let text = String::from_utf8_lossy(&err);
            Err(text
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map_or_else(|| "ffmpeg failed".to_owned(), |l| l.trim().to_owned()))
        }
        Err(_) => Err("ffmpeg took too long".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(json: serde_json::Value) -> Result<MediaRecipe, String> {
        let r: MediaRecipe = serde_json::from_value(json).map_err(|e| e.to_string())?;
        normalize(&r, MediaKind::Picture)
    }

    fn video(json: serde_json::Value) -> Result<MediaRecipe, String> {
        let r: MediaRecipe = serde_json::from_value(json).map_err(|e| e.to_string())?;
        normalize(&r, MediaKind::Video)
    }

    #[test]
    fn picture_recipes_are_checked() {
        use serde_json::json;
        assert!(picture(json!({ "kind": "picture", "format": "jpeg", "width": 1280 })).is_ok());
        assert!(picture(json!({ "kind": "picture", "format": "png" })).is_ok());
        for bad in [
            json!({ "kind": "picture", "format": "png", "quality": 80 }),
            json!({ "kind": "picture", "format": "jpeg", "quality": 0 }),
            json!({ "kind": "picture", "format": "jpeg", "quality": 101 }),
            json!({ "kind": "picture", "format": "jpeg", "width": 15 }),
            json!({ "kind": "picture", "format": "jpeg", "height": 7681 }),
            json!({ "kind": "picture", "format": "gif" }),
            json!({ "kind": "picture", "format": "png", "fit": "zoom" }),
            json!({ "kind": "picture", "format": "png", "extra": 1 }),
        ] {
            assert!(picture(bad.clone()).is_err(), "{bad}");
        }
        // A picture recipe needs a picture.
        let r: MediaRecipe =
            serde_json::from_value(json!({ "kind": "picture", "format": "png" })).unwrap();
        assert!(normalize(&r, MediaKind::Video).is_err());
        // `fit` only counts with both sizes: these two make the same file.
        assert_eq!(
            picture(json!({ "kind": "picture", "format": "png", "width": 640, "fit": "cover" })),
            picture(json!({ "kind": "picture", "format": "png", "width": 640 }))
        );
    }

    #[test]
    fn video_recipes_are_checked() {
        use serde_json::json;
        assert!(video(json!({ "kind": "video", "video": "copy", "audio": "aac" })).is_ok());
        assert!(
            video(json!({ "kind": "video", "video": "h264", "width": 1280, "height": 720, "fps": 25, "video_bitrate_kbps": 2500, "audio": "aac", "audio_bitrate_kbps": 96 }))
                .is_ok()
        );
        for bad in [
            json!({ "kind": "video", "video": "copy", "width": 1280 }),
            json!({ "kind": "video", "video": "copy", "fps": 25 }),
            json!({ "kind": "video", "video": "copy", "video_bitrate_kbps": 1000 }),
            json!({ "kind": "video", "video": "h264", "width": 1281 }),
            json!({ "kind": "video", "video": "h264", "width": 8000 }),
            json!({ "kind": "video", "video": "h264", "fps": 0 }),
            json!({ "kind": "video", "video": "h264", "fps": 240 }),
            json!({ "kind": "video", "video": "h264", "video_bitrate_kbps": 50 }),
            json!({ "kind": "video", "video": "h264", "video_bitrate_kbps": 60000 }),
            json!({ "kind": "video", "video": "h264", "audio": "copy", "audio_bitrate_kbps": 128 }),
            json!({ "kind": "video", "video": "h264", "audio": "aac", "audio_bitrate_kbps": 1000 }),
            json!({ "kind": "video", "video": "vp9" }),
            json!({ "kind": "video" }),
        ] {
            assert!(video(bad.clone()).is_err(), "{bad}");
        }
        // AAC gets its default bit rate, so both forms are the same recipe.
        assert_eq!(
            video(json!({ "kind": "video", "video": "h264", "audio": "aac" })),
            video(
                json!({ "kind": "video", "video": "h264", "audio": "aac", "audio_bitrate_kbps": 128 })
            )
        );
    }

    fn joined(args: &[String]) -> String {
        args.join(" ")
    }

    #[test]
    fn picture_arguments() {
        let src = Path::new("/m/a.png");
        let dst = Path::new("/m/.variant-b.jpg");
        let r = PictureRecipe {
            format: PictureFormat::Jpeg,
            width: Some(1280),
            height: Some(720),
            fit: MediaFit::Contain,
            quality: Some(90),
        };
        let a = joined(&picture_args(&r, src, dst));
        assert!(
            a.starts_with("-nostdin -v error -y -i /m/a.png -frames:v 1"),
            "{a}"
        );
        assert!(a.contains("scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2:color=black"), "{a}");
        assert!(a.contains("-c:v mjpeg -q:v 5"), "{a}");
        assert!(a.ends_with("-f image2 -update 1 /m/.variant-b.jpg"), "{a}");

        let r = PictureRecipe {
            format: PictureFormat::Png,
            width: None,
            height: Some(480),
            fit: MediaFit::Contain,
            quality: None,
        };
        let a = joined(&picture_args(&r, src, dst));
        assert!(a.contains("-vf scale=-1:480,setsar=1 -c:v png"), "{a}");
        let r = PictureRecipe {
            format: PictureFormat::Png,
            width: None,
            height: None,
            fit: MediaFit::Contain,
            quality: None,
        };
        assert!(!joined(&picture_args(&r, src, dst)).contains("-vf"));
        let cover = fit_filter(Some(100), Some(50), MediaFit::Cover, false).unwrap();
        assert_eq!(
            cover,
            "scale=100:50:force_original_aspect_ratio=increase,crop=100:50"
        );
        let stretch = fit_filter(Some(100), Some(50), MediaFit::Stretch, true).unwrap();
        assert_eq!(stretch, "scale=100:50");
    }

    #[test]
    fn jpeg_quality_maps_to_qscale() {
        assert_eq!(jpeg_qscale(100), 2);
        assert_eq!(jpeg_qscale(1), 31);
        assert!(jpeg_qscale(50) > 2 && jpeg_qscale(50) < 31);
        assert!(jpeg_qscale(90) <= jpeg_qscale(80));
    }

    #[test]
    fn video_arguments() {
        let src = Path::new("/m/a.ts");
        let dst = Path::new("/m/.variant-b.ts");
        let r = VideoRecipe {
            video: VariantVideoCodec::H264,
            width: Some(1280),
            height: None,
            fit: MediaFit::Contain,
            fps: Some(25.0),
            video_bitrate_kbps: Some(2500),
            audio: VariantAudioCodec::Aac,
            audio_bitrate_kbps: Some(96),
        };
        let a = joined(&video_args(&r, src, dst, 1000));
        assert!(
            a.starts_with(
                "-nostdin -v error -nostats -progress pipe:1 -y -i /m/a.ts -map 0:v:0 -map 0:a:0?"
            ),
            "{a}"
        );
        assert!(a.contains("-vf scale=1280:-2,fps=25,setsar=1,format=yuv420p -c:v libx264 -preset veryfast -b:v 2500k -maxrate 2500k -bufsize 5000k"), "{a}");
        assert!(
            a.contains("-force_key_frames expr:gte(t,n_forced*2)"),
            "{a}"
        );
        assert!(a.contains("-c:a aac -ac 2 -b:a 96k"), "{a}");
        assert!(a.ends_with("-fs 1000 -f mpegts /m/.variant-b.ts"), "{a}");

        let r = VideoRecipe {
            video: VariantVideoCodec::Copy,
            width: None,
            height: None,
            fit: MediaFit::Contain,
            fps: None,
            video_bitrate_kbps: None,
            audio: VariantAudioCodec::None,
            audio_bitrate_kbps: None,
        };
        let a = joined(&video_args(&r, src, dst, 1000));
        assert!(!a.contains("0:a:0"), "{a}");
        assert!(a.contains("-c:v copy -an"), "{a}");

        let r = VideoRecipe {
            video: VariantVideoCodec::Hevc,
            width: Some(640),
            height: Some(360),
            fit: MediaFit::Contain,
            fps: None,
            video_bitrate_kbps: None,
            audio: VariantAudioCodec::Copy,
            audio_bitrate_kbps: None,
        };
        let a = joined(&video_args(&r, src, dst, 1000));
        assert!(a.contains("force_divisible_by=2"), "{a}");
        assert!(a.contains("-c:v libx265"), "{a}");
        assert!(a.contains("-crf 28"), "{a}");
        assert!(a.contains("-c:a copy"), "{a}");
    }

    #[test]
    fn progress_lines() {
        assert_eq!(progress_seconds("out_time_us=1500000"), Some(1.5));
        assert_eq!(progress_seconds("out_time_ms=2000000"), Some(2.0));
        assert_eq!(progress_seconds("out_time_us=N/A"), None);
        assert_eq!(progress_seconds("out_time_us=-5"), None);
        assert_eq!(progress_seconds("progress=continue"), None);
    }

    #[test]
    fn summaries_and_outputs() {
        let p = MediaRecipe::Picture(PictureRecipe {
            format: PictureFormat::Jpeg,
            width: Some(1280),
            height: Some(720),
            fit: MediaFit::Contain,
            quality: None,
        });
        assert_eq!(summary(&p), "1280x720 JPEG");
        assert_eq!(output_of(&p), (MediaKind::Picture, "jpeg", "jpg"));
        let v = MediaRecipe::Video(VideoRecipe {
            video: VariantVideoCodec::H264,
            width: None,
            height: Some(720),
            fit: MediaFit::Contain,
            fps: None,
            video_bitrate_kbps: Some(2500),
            audio: VariantAudioCodec::Aac,
            audio_bitrate_kbps: Some(128),
        });
        assert_eq!(summary(&v), "H.264 720p 2500 kb/s, AAC");
        assert_eq!(output_of(&v), (MediaKind::Video, "ts", "ts"));
        assert_eq!(estimate_bytes(&v, 10, Some(10.0)), 3_942_000);
    }

    #[test]
    fn conversion_recipes_are_checked() {
        use serde_json::json;
        let make = |json: serde_json::Value, source| -> Result<MediaRecipe, String> {
            let r: MediaRecipe = serde_json::from_value(json).map_err(|e| e.to_string())?;
            normalize(&r, source)
        };
        let clip = |j| make(j, MediaKind::Picture);
        // Defaults are filled in: 10 s, 25 fps, silent audio; both forms are one recipe.
        assert_eq!(
            clip(json!({ "kind": "picture_to_video", "video": "h264" })),
            clip(
                json!({ "kind": "picture_to_video", "video": "h264", "duration_s": 10, "fps": 25, "audio": "silence", "fit": "cover" })
            )
        );
        assert!(
            clip(json!({ "kind": "picture_to_video", "video": "hevc", "duration_s": 3600, "width": 1920, "height": 1080, "fps": 30, "video_bitrate_kbps": 4000, "audio": "none" }))
                .is_ok()
        );
        for bad in [
            json!({ "kind": "picture_to_video", "video": "h264", "duration_s": 0 }),
            json!({ "kind": "picture_to_video", "video": "h264", "duration_s": 3601 }),
            json!({ "kind": "picture_to_video", "video": "h264", "width": 1281 }),
            json!({ "kind": "picture_to_video", "video": "h264", "height": 15 }),
            json!({ "kind": "picture_to_video", "video": "h264", "fps": 0 }),
            json!({ "kind": "picture_to_video", "video": "h264", "fps": 121 }),
            json!({ "kind": "picture_to_video", "video": "h264", "video_bitrate_kbps": 99 }),
            json!({ "kind": "picture_to_video", "video": "copy" }),
            json!({ "kind": "picture_to_video", "video": "h264", "audio": "aac" }),
            json!({ "kind": "picture_to_video" }),
            json!({ "kind": "picture_to_video", "video": "h264", "extra": 1 }),
        ] {
            assert!(clip(bad.clone()).is_err(), "{bad}");
        }
        // Only a picture can become a video, only a video a picture.
        let p2v = json!({ "kind": "picture_to_video", "video": "h264" });
        assert!(make(p2v, MediaKind::Video).is_err());
        let v2p = json!({ "kind": "video_to_picture", "format": "jpeg", "at_s": 2.5 });
        assert!(make(v2p.clone(), MediaKind::Video).is_ok());
        assert!(make(v2p, MediaKind::Picture).is_err());
        let frame = |j| make(j, MediaKind::Video);
        assert_eq!(
            frame(json!({ "kind": "video_to_picture", "format": "png" })),
            frame(
                json!({ "kind": "video_to_picture", "format": "png", "at_s": 0, "fit": "cover", "width": null })
            )
        );
        for bad in [
            json!({ "kind": "video_to_picture", "format": "png", "at_s": -1 }),
            json!({ "kind": "video_to_picture", "format": "png", "at_s": 86401 }),
            json!({ "kind": "video_to_picture", "format": "png", "quality": 80 }),
            json!({ "kind": "video_to_picture", "format": "jpeg", "quality": 101 }),
            json!({ "kind": "video_to_picture", "format": "jpeg", "width": 8000 }),
            json!({ "kind": "video_to_picture", "format": "gif" }),
            json!({ "kind": "video_to_picture" }),
        ] {
            assert!(frame(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn picture_to_video_arguments() {
        let src = Path::new("/m/a.png");
        let dst = Path::new("/m/.variant-b.ts");
        let mut r = PictureToVideoRecipe {
            duration_s: 10,
            video: PictureVideoCodec::H264,
            width: Some(1920),
            height: Some(1080),
            fit: MediaFit::Contain,
            fps: Some(25.0),
            video_bitrate_kbps: None,
            audio: PictureVideoAudio::Silence,
        };
        let a = joined(&picture_video_args(&r, src, dst, 1000));
        assert!(
            a.starts_with(
                "-nostdin -v error -nostats -progress pipe:1 -y -loop 1 -framerate 25 -i /m/a.png -f lavfi -i anullsrc=channel_layout=stereo:sample_rate=48000 -map 0:v:0 -map 1:a:0"
            ),
            "{a}"
        );
        assert!(a.contains("force_divisible_by=2"), "{a}");
        assert!(a.contains("fps=25,setsar=1,format=yuv420p"), "{a}");
        assert!(
            a.contains("-c:v libx264 -preset veryfast -tune stillimage -crf 23"),
            "{a}"
        );
        assert!(
            a.contains("-force_key_frames expr:gte(t,n_forced*2)"),
            "{a}"
        );
        assert!(a.contains("-c:a aac -ac 2 -ar 48000 -b:a 64k"), "{a}");
        assert!(
            a.ends_with("-t 10 -fs 1000 -f mpegts /m/.variant-b.ts"),
            "{a}"
        );

        // No size: the picture's own, rounded down to even. No audio: no second input.
        r.width = None;
        r.height = None;
        r.video = PictureVideoCodec::Hevc;
        r.video_bitrate_kbps = Some(1500);
        r.audio = PictureVideoAudio::None;
        let a = joined(&picture_video_args(&r, src, dst, 1000));
        assert!(
            a.contains("-vf scale=trunc(iw/2)*2:trunc(ih/2)*2,fps=25"),
            "{a}"
        );
        assert!(a.contains("-c:v libx265"), "{a}");
        assert!(
            a.contains("-b:v 1500k -maxrate 1500k -bufsize 3000k"),
            "{a}"
        );
        assert!(!a.contains("lavfi") && !a.contains("1:a:0"), "{a}");
        assert!(a.contains("-an"), "{a}");
    }

    #[test]
    fn frame_arguments() {
        let src = Path::new("/m/a.ts");
        let dst = Path::new("/m/.variant-b.jpg");
        let r = VideoToPictureRecipe {
            at_s: 2.5,
            format: PictureFormat::Jpeg,
            width: Some(640),
            height: None,
            fit: MediaFit::Contain,
            quality: Some(90),
        };
        let a = joined(&frame_args(&r, src, dst));
        assert!(
            a.starts_with("-nostdin -v error -y -ss 2.5 -i /m/a.ts -map 0:v:0 -frames:v 1"),
            "{a}"
        );
        assert!(a.contains("scale=640:-1"), "{a}");
        assert!(a.contains("-c:v mjpeg -q:v 5"), "{a}");
        // The first frame needs no seek.
        let first = VideoToPictureRecipe { at_s: 0.0, ..r };
        assert!(!joined(&frame_args(&first, src, dst)).contains("-ss"));
    }

    #[test]
    fn conversions_summaries_and_outputs() {
        let p2v = MediaRecipe::PictureToVideo(PictureToVideoRecipe {
            duration_s: 10,
            video: PictureVideoCodec::H264,
            width: Some(1920),
            height: Some(1080),
            fit: MediaFit::Contain,
            fps: Some(25.0),
            video_bitrate_kbps: None,
            audio: PictureVideoAudio::Silence,
        });
        assert_eq!(summary(&p2v), "10 s H.264 1920x1080, silent AAC");
        assert_eq!(output_of(&p2v), (MediaKind::Video, "ts", "ts"));
        assert!(estimate_bytes(&p2v, 100, None) >= 1024 * 1024);
        let v2p = MediaRecipe::VideoToPicture(VideoToPictureRecipe {
            at_s: 5.0,
            format: PictureFormat::Jpeg,
            width: Some(640),
            height: Some(360),
            fit: MediaFit::Contain,
            quality: None,
        });
        assert_eq!(summary(&v2p), "frame at 5 s, 640x360 JPEG");
        assert_eq!(output_of(&v2p), (MediaKind::Picture, "jpeg", "jpg"));
    }
}
