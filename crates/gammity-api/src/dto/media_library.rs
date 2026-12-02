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
