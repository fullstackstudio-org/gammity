//! Types of the media library (`/api/v1/media`): the pictures and videos uploaded for stream
//! fallbacks. See `docs/media-library.md`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a library file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    /// A still picture (PNG or JPEG): the source of an `image` input.
    Picture,
    /// A video (a transport stream file): the source of a looping `file` input.
    Video,
}

/// A stream input that uses a library file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaUse {
    /// The stream.
    pub stream: String,
    /// The input of the stream.
    pub input: String,
}

/// One file of the media library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaFile {
    /// The library id (`m` and twelve hex digits). It is also the stem of the stored file name.
    pub id: String,
    /// The display name: the name of the uploaded file, or what it was renamed to.
    pub name: String,
    /// Picture or video.
    pub kind: MediaKind,
    /// The stored format: `png`, `jpeg` or `ts`. An uploaded MP4 is stored as `ts`.
    pub format: String,
    /// Size of the stored file.
    pub size_bytes: u64,
    /// Picture width in pixels, when known.
    pub width: Option<u32>,
    /// Picture height in pixels, when known.
    pub height: Option<u32>,
    /// Length of a video in seconds, when known (needs ffmpeg at upload time).
    pub duration_s: Option<f64>,
    /// When the file was uploaded, in milliseconds since the Unix epoch.
    pub created_ms: i64,
    /// Of a video: the codec of its video stream in ffmpeg's name (`h264`, `mpeg2video`), when
    /// known (needs ffmpeg). The dashboard uses it to tell whether a browser can play the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    /// Of a video: the codec of its first audio stream (`aac`, `ac3`, `mp2`); none without audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
    /// The format the file was uploaded in, when it was converted (`mp4`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted_from: Option<String>,
    /// The absolute path of the stored file on this node: what `path` of an `image` or `file`
    /// input holds.
    pub path: String,
    /// Where the thumbnail is (`GET`, a JPEG). A video without ffmpeg has none (404).
    pub thumbnail_url: String,
    /// The stream inputs that use the file.
    pub used_by: Vec<MediaUse>,
    /// Of a variant: the id of the original it belongs to. Originals have none. The tree is
    /// flat: a variant made from another variant still names the original.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Of a variant: the id of the file it was made from (the original, or another variant of
    /// it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Of a variant: how it was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<MediaRecipe>,
    /// Whether the file can be used. Uploads are always `ready`; a variant is `processing`
    /// while ffmpeg makes it.
    pub status: MediaStatus,
    /// Of a variant that is `processing`: how far it is, from 0 to 1, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    /// Of a variant that `failed`: why (`interrupted` when gammity stopped while it was made).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Of an original: the ids of its variants, newest first. Empty for a variant.
    pub variants: Vec<String>,
    /// Of an original: how many places of the config use one of its variants (the sum of
    /// their `used_by`). 0 for a variant.
    pub used_by_variants: usize,
    /// Only in `GET /media/{id}` of an original: its variants as full items, newest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_items: Option<Vec<MediaFile>>,
}

/// Whether a library file can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaStatus {
    /// The file is in place.
    #[default]
    Ready,
    /// ffmpeg is making the variant (or it waits for its turn).
    Processing,
    /// Making the variant failed; see `error`. Posting the same recipe again retries it.
    Failed,
}

/// How a variant is made from its source. A picture recipe needs a picture, a video recipe a
/// video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MediaRecipe {
    /// A picture: converted and/or resized.
    Picture(PictureRecipe),
    /// A video: transcoded and/or resized; always an MPEG transport stream.
    Video(VideoRecipe),
    /// A video made of a picture: the picture held for a while, as a looping clip. The result
    /// is a video.
    PictureToVideo(PictureToVideoRecipe),
    /// A picture made of a video: one frame. The result is a picture.
    VideoToPicture(VideoToPictureRecipe),
}

/// The output format of a picture variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PictureFormat {
    /// PNG (lossless).
    Png,
    /// JPEG; `quality` sets the compression.
    Jpeg,
}

/// How a picture or video is fitted into a `width` and `height` that are both given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaFit {
    /// Scaled to fit inside, keeping the aspect ratio; the rest is padded black.
    #[default]
    Contain,
    /// Scaled to cover the whole size, keeping the aspect ratio; what sticks out is cut off.
    Cover,
    /// Scaled to exactly the size; the aspect ratio changes.
    Stretch,
}

/// A picture variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PictureRecipe {
    /// PNG or JPEG.
    pub format: PictureFormat,
    /// Width in pixels (16 to 7680). Without it the width follows from the height and the
    /// aspect ratio; without both the size stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height in pixels (16 to 7680).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// How the picture fits when both `width` and `height` are given.
    #[serde(default)]
    pub fit: MediaFit,
    /// JPEG quality, 1 (smallest) to 100 (best); `jpeg` only. Without it ffmpeg's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
}

/// The video codec of a video variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VariantVideoCodec {
    /// The video is copied as it is (no size, frame rate or bit rate change).
    Copy,
    /// H.264 (libx264).
    H264,
    /// H.265 (libx265).
    Hevc,
}

/// The audio of a video variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VariantAudioCodec {
    /// The first audio track is copied as it is.
    #[default]
    Copy,
    /// The first audio track is encoded to AAC (stereo).
    Aac,
    /// No audio.
    None,
}

/// A video variant. The result is always an MPEG transport stream with the first video and
/// the first audio track of the source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VideoRecipe {
    /// Copy, H.264 or H.265. Size, frame rate and bit rate need `h264` or `hevc`.
    pub video: VariantVideoCodec,
    /// Width in pixels (16 to 7680, even).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height in pixels (16 to 7680, even).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// How the video fits when both `width` and `height` are given.
    #[serde(default)]
    pub fit: MediaFit,
    /// Frame rate (1 to 120).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Video bit rate in kbit/s (100 to 50000). Without it a constant quality is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_bitrate_kbps: Option<u32>,
    /// Copy, AAC or none (default copy).
    #[serde(default)]
    pub audio: VariantAudioCodec,
    /// AAC bit rate in kbit/s (32 to 512); `aac` only. Default 128.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_bitrate_kbps: Option<u32>,
}

/// The video codec of a video made of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PictureVideoCodec {
    /// H.264 (libx264).
    H264,
    /// H.265 (libx265).
    Hevc,
}

/// The audio of a video made of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PictureVideoAudio {
    /// A silent AAC track (stereo, 48 kHz), so players and outputs that expect audio work.
    #[default]
    Silence,
    /// No audio track.
    None,
}

fn default_clip_seconds() -> u32 {
    10
}

/// A video made of a picture: the picture shown for `duration_s`, encoded as an MPEG transport
/// stream with a keyframe every 2 s that loops seamlessly (a `file` input repeats it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PictureToVideoRecipe {
    /// Length of the clip in seconds (1 to 3600). Default 10.
    #[serde(default = "default_clip_seconds")]
    pub duration_s: u32,
    /// H.264 or H.265.
    pub video: PictureVideoCodec,
    /// Width in pixels (16 to 7680, even). Without both sizes the picture's size is used
    /// (rounded down to even); one size keeps the aspect ratio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height in pixels (16 to 7680, even).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// How the picture fits when both `width` and `height` are given.
    #[serde(default)]
    pub fit: MediaFit,
    /// Frame rate (1 to 120). Default 25.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Video bit rate in kbit/s (100 to 50000). Without it a constant quality is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_bitrate_kbps: Option<u32>,
    /// Silent AAC (default) or no audio.
    #[serde(default)]
    pub audio: PictureVideoAudio,
}

/// A picture made of a video: the frame at `at_s`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VideoToPictureRecipe {
    /// The position of the frame in seconds (0 to 86400). Default 0 (the first frame).
    #[serde(default)]
    pub at_s: f64,
    /// PNG or JPEG.
    pub format: PictureFormat,
    /// Width in pixels (16 to 7680). Without it the width follows from the height and the
    /// aspect ratio; without both the size stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height in pixels (16 to 7680).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// How the frame fits when both `width` and `height` are given.
    #[serde(default)]
    pub fit: MediaFit,
    /// JPEG quality, 1 (smallest) to 100 (best); `jpeg` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
}

/// Body of `POST /media/{id}/variants`: the recipe and an optional name. The recipe may also be
/// sent flat (its fields, with `kind`, at the top level next to `name`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaVariantCreate {
    /// The recipe.
    pub recipe: MediaRecipe,
    /// The display name; without it one is made from the source name and the recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The limits the library applies to an upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaLimits {
    /// Largest picture, in bytes.
    pub max_picture_bytes: u64,
    /// Largest video, in bytes (`settings.media.max_video_mb`).
    pub max_video_bytes: u64,
}

/// Answer of `GET /media`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaLibrary {
    /// The files, newest first.
    pub items: Vec<MediaFile>,
    /// What an upload may be.
    pub limits: MediaLimits,
    /// Whether this node is part of a cluster. The files live on this node only: a stream that
    /// runs, or is transcoded, on another node needs the file there too.
    pub cluster: bool,
    /// Whether ffmpeg was found: thumbnails of videos, the length of a video and uploads of MP4
    /// files need it.
    pub ffmpeg: bool,
}

/// A file an upload did not accept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaRejected {
    /// The name the client gave the file.
    pub name: String,
    /// Error code, for example `media_type`, `media_too_large`, `media_invalid`.
    pub code: String,
    /// Why.
    pub message: String,
}

/// Answer of `POST /media`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaUploaded {
    /// The files that were stored.
    pub uploaded: Vec<MediaFile>,
    /// The files that were refused, with the reason; the others are stored regardless.
    pub rejected: Vec<MediaRejected>,
}

/// Body of `PATCH /media/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaRename {
    /// The new display name. The stored file keeps its name, so nothing that uses the file
    /// changes.
    pub name: String,
}

/// Answer of `DELETE /media/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MediaDeleted {
    /// The id that was removed.
    pub id: String,
    /// Of an original: the ids of its variants that were removed with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
    /// With `?force=true` on a file that was in use: the inputs that now point to a file that
    /// is gone. They stay in the config and fail until they get another file.
    pub affected: Vec<MediaUse>,
}

/// What a bulk `set_fallback` puts at the end of the inputs of each stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BulkFallbackKind {
    /// A picture of the library: an `image` input.
    Picture,
    /// A video of the library: a looping `file` input.
    Video,
    /// No fallback: the fallback input is removed.
    None,
}

/// The fallback of the bulk action `set_fallback`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkFallback {
    /// Picture, video or none.
    pub kind: BulkFallbackKind,
    /// The library id of the picture or video (not for `none`). It must be a picture for
    /// `picture` and a video for `video`.
    #[serde(default)]
    pub media: Option<String>,
    /// Text drawn on a picture (`image` input `text`); optional, `picture` only.
    #[serde(default)]
    pub text: Option<String>,
}
