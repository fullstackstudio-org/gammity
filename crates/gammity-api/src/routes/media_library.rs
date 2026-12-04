//! The media library routes (`/api/v1/media`): upload, list, thumbnail, rename, delete.
//!
//! Reading is for every dashboard role; uploading, renaming and deleting are operator actions
//! (see `auth::roles`). Nothing here writes the config: a stream refers to a file by its
//! absolute path, and deleting a file that the config uses is always refused (409).
//! See `docs/media-library.md`.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::path::{Path as FsPath, PathBuf};
use std::time::SystemTime;

use axum::Json;
use axum::body::Body;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_config::model::Config;
use tokio::io::AsyncWriteExt;

use crate::ApiState;
use crate::dto::{
    ErrorDetail, MediaDeleted, MediaFile, MediaKind, MediaLibrary, MediaLimits, MediaRecipe,
    MediaRejected, MediaRename, MediaStatus, MediaUploaded,
};
use crate::media_library::sniff::{self, Format};
use crate::media_library::{
    self as lib, LIBRARY, Library, MAX_PICTURE_BYTES, Meta, display_name, tool, valid_id, variant,
};
use crate::router::{fail, ok};
use crate::session_stats::record::unix_ms;

const MIB: u64 = 1024 * 1024;

fn library(api: &ApiState) -> (Library, std::sync::Arc<Config>) {
    let config = api.config().config();
    (Library::of(&config, api.config().path()), config)
}

fn max_video_bytes(config: &Config) -> u64 {
    u64::from(config.settings.media.max_video_mb) * MIB
}

fn ffmpeg_of(config: &Config) -> Option<PathBuf> {
    gammity_core::ffmpeg::detect_ffmpeg(config.settings.ffmpeg_path.as_deref())
}

fn not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "media_not_found",
        &format!("there is no media file '{id}'"),
        &[],
    )
}

/// Turns a variant left `processing` by a process that no longer runs its job (gammity stopped
/// while it was made) into `failed` / `interrupted`, which can be retried.
async fn settle(api: &ApiState, library: &Library, meta: Meta) -> Meta {
    if meta.status != MediaStatus::Processing || api.media_variants().is_active(&meta.id) {
        return meta;
    }
    let _one_at_a_time = LIBRARY.lock().await;
    let Some(mut current) = library.get(&meta.id).await else {
        return meta;
    };
    if current.status == MediaStatus::Processing && !api.media_variants().is_active(&current.id) {
        current.status = MediaStatus::Failed;
        current.error = Some(variant::INTERRUPTED.to_owned());
        let _ = tokio::fs::remove_file(variant::temp_path(library, &current)).await;
        if let Err(e) = library.save_meta(&current).await {
            tracing::error!("media library: {e}");
        }
    }
    current
}

/// Every record, newest first, with interrupted variants settled.
async fn all(api: &ApiState, library: &Library) -> Vec<Meta> {
    let mut out = Vec::new();
    for meta in library.list().await {
        out.push(settle(api, library, meta).await);
    }
    out
}

/// The answer for one record; `all` is every record (for the variants of an original).
async fn to_file(
    api: &ApiState,
    library: &Library,
    config: &Config,
    meta: &Meta,
    all: &[Meta],
) -> MediaFile {
    let path = library.data_path(meta);
    let size_bytes = if meta.status == MediaStatus::Ready {
        tokio::fs::metadata(&path).await.map_or(0, |m| m.len())
    } else {
        0
    };
    let children: Vec<&Meta> = if meta.parent.is_none() {
        all.iter()
            .filter(|m| m.parent.as_deref() == Some(meta.id.as_str()))
            .collect()
    } else {
        Vec::new()
    };
    let used_by_variants = children
        .iter()
        .map(|c| lib::uses(config, &library.data_path(c)).len())
        .sum();
    MediaFile {
        id: meta.id.clone(),
        name: meta.name.clone(),
        kind: meta.kind,
        format: meta.format.clone(),
        size_bytes,
        width: meta.width,
        height: meta.height,
        duration_s: meta.duration_s,
        created_ms: meta.created_ms,
        video_codec: meta.video_codec.clone(),
        audio_codec: meta.audio_codec.clone(),
        converted_from: meta.converted_from.clone(),
        // The stored file of an id can be replaced: the query makes a replaced file's
        // thumbnail a new URL, so a browser cache never shows the old one.
        thumbnail_url: format!(
            "/api/v1/media/{}/thumbnail{}",
            meta.id,
            version_of(&path).await
        ),
        used_by: lib::uses(config, &path),
        path: path.to_string_lossy().into_owned(),
        parent: meta.parent.clone(),
        source: meta.source.clone(),
        recipe: meta.recipe.clone(),
        status: meta.status,
        progress: if meta.status == MediaStatus::Processing {
            api.media_variants().progress(&meta.id)
        } else {
            None
        },
        error: meta.error.clone(),
        variants: children.iter().map(|c| c.id.clone()).collect(),
        used_by_variants,
        variant_items: None,
    }
}

/// `?v=<modified time in ms>` of the stored file, empty when it cannot be read.
async fn version_of(path: &FsPath) -> String {
    let modified = tokio::fs::metadata(path)
        .await
        .and_then(|m| m.modified())
        .map(unix_ms);
    modified.map_or_else(|_| String::new(), |ms| format!("?v={ms}"))
}

/// Reads the codecs of a ready video that was stored before the library kept them, once, and
/// remembers them. Without ffmpeg nothing changes.
async fn backfill_codecs(library: &Library, config: &Config, meta: &mut Meta) {
    if meta.kind != MediaKind::Video
        || meta.status != MediaStatus::Ready
        || meta.video_codec.is_some()
    {
        return;
    }
    let Some(ffmpeg) = ffmpeg_of(config) else {
        return;
    };
    let Ok(info) = tool::info(&ffmpeg, &library.data_path(meta)).await else {
        return;
    };
    if info.video_codec.is_none() {
        return;
    }
    let _one_at_a_time = LIBRARY.lock().await;
    if let Some(mut current) = library.get(&meta.id).await {
        current.video_codec = info.video_codec;
        current.audio_codec = info.audio_codec;
        if library.save_meta(&current).await.is_ok() {
            *meta = current;
        }
    }
}

/// Query of `GET /media`.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct ListQuery {
    /// Only originals (no variants).
    #[serde(default)]
    originals: bool,
}

/// `GET /media` (`?originals=true`: without the variants).
pub(crate) async fn list(State(api): State<ApiState>, Query(query): Query<ListQuery>) -> Response {
    let (library, config) = library(&api);
    let metas = all(&api, &library).await;
    let mut items = Vec::new();
    for meta in metas
        .iter()
        .filter(|m| !query.originals || m.parent.is_none())
    {
        items.push(to_file(&api, &library, &config, meta, &metas).await);
    }
    ok(
        &api,
        &MediaLibrary {
            items,
            limits: MediaLimits {
                max_picture_bytes: MAX_PICTURE_BYTES,
                max_video_bytes: max_video_bytes(&config),
            },
            cluster: api.cluster().is_some() || config.cluster.is_some(),
            ffmpeg: ffmpeg_of(&config).is_some(),
        },
    )
}

/// One item; an original comes with its variants as full items (`variant_items`).
async fn detail(api: &ApiState, library: &Library, config: &Config, id: &str) -> Option<MediaFile> {
    library.get(id).await?;
    let mut metas = all(api, library).await;
    let at = metas.iter().position(|m| m.id == id)?;
    let mut probed = metas[at].clone();
    backfill_codecs(library, config, &mut probed).await;
    metas[at] = probed;
    let meta = &metas[at];
    let mut file = to_file(api, library, config, meta, &metas).await;
    if meta.parent.is_none() {
        let mut items = Vec::new();
        for child in metas.iter().filter(|m| m.parent.as_deref() == Some(id)) {
            items.push(to_file(api, library, config, child, &metas).await);
        }
        file.variant_items = Some(items);
    }
    Some(file)
}

/// `GET /media/{id}`.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let (library, config) = library(&api);
    match detail(&api, &library, &config, &id).await {
        Some(file) => ok(&api, &file),
        None => not_found(&id),
    }
}

fn jpeg_response(data: Vec<u8>, content_type: &'static str) -> Response {
    let mut r = Response::new(Body::from(data));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    // An id never changes what it shows.
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

/// `GET /media/{id}/thumbnail`: a JPEG of the picture or of a frame of the video. Made on the
/// first request when the upload could not make it; without ffmpeg a small picture is sent as
/// it is and anything else is a 404.
pub(crate) async fn thumbnail(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let (library, config) = library(&api);
    let Some(meta) = library.get(&id).await else {
        return not_found(&id);
    };
    if let Ok(data) = tokio::fs::read(library.thumb_path(&id)).await {
        return jpeg_response(data, "image/jpeg");
    }
    let path = library.data_path(&meta);
    if let Some(ffmpeg) = ffmpeg_of(&config)
        && let Ok(data) = tool::thumbnail(&ffmpeg, &path, meta.kind == MediaKind::Video).await
    {
        let _ = tokio::fs::write(library.thumb_path(&id), &data).await;
        return jpeg_response(data, "image/jpeg");
    }
    if meta.kind == MediaKind::Picture
        && let Ok(data) = tokio::fs::read(&path).await
        && data.len() <= 1024 * 1024
    {
        let content_type = if meta.format == "png" {
            "image/png"
        } else {
            "image/jpeg"
        };
        return jpeg_response(data, content_type);
    }
    fail(
        StatusCode::NOT_FOUND,
        "thumbnail_unavailable",
        "there is no thumbnail for this file (ffmpeg is needed to make one)",
        &[],
    )
}

/// One byte range of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    /// No usable `Range` header (none, or several ranges, which are answered with the whole file).
    Whole,
    /// `start..=end`, inside the file.
    Part(u64, u64),
    /// A range that starts beyond the end of the file (or an empty file): 416.
    Unsatisfiable,
}

/// Reads a `Range: bytes=...` header for a file of `length` bytes. Only one range is honoured: a
/// list of ranges, another unit or a header that does not parse is ignored, as RFC 9110 allows.
fn span_of(range: Option<&str>, length: u64) -> Span {
    let Some(spec) = range.and_then(|r| r.trim().strip_prefix("bytes=")) else {
        return Span::Whole;
    };
    if spec.contains(',') {
        return Span::Whole;
    }
    let Some((from, to)) = spec.trim().split_once('-') else {
        return Span::Whole;
    };
    let (from, to) = (from.trim(), to.trim());
    let (start, end) = if from.is_empty() {
        // `-n`: the last n bytes.
        let Ok(n) = to.parse::<u64>() else {
            return Span::Whole;
        };
        if n == 0 || length == 0 {
            return Span::Unsatisfiable;
        }
        (length.saturating_sub(n), length - 1)
    } else {
        let Ok(start) = from.parse::<u64>() else {
            return Span::Whole;
        };
        let end = if to.is_empty() {
            u64::MAX
        } else {
            match to.parse::<u64>() {
                Ok(e) if e >= start => e,
                _ => return Span::Whole,
            }
        };
        if start >= length {
            return Span::Unsatisfiable;
        }
        (start, end.min(length - 1))
    };
    Span::Part(start, end)
}

/// Streams the stored file of `id` from disk, with byte ranges. `inline` plays it in the page
/// (`/play`); otherwise it is a download named after the display name (`/file`).
async fn serve(api: &ApiState, id: &str, range: Option<&str>, inline: bool) -> Response {
    use tokio::io::AsyncSeekExt;
    let (library, _config) = library(api);
    let Some(meta) = library.get(id).await else {
        return not_found(id);
    };
    // A variant that is being made (or failed) has no file yet: 404 like any missing file.
    let Ok(mut opened) = tokio::fs::File::open(library.data_path(&meta)).await else {
        return not_found(id);
    };
    let length = opened.metadata().await.map_or(0, |m| m.len());
    let content_type = match meta.format.as_str() {
        "png" => "image/png",
        "jpeg" => "image/jpeg",
        _ => "video/mp2t",
    };
    let span = span_of(range, length);
    if span == Span::Unsatisfiable {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
        r.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes */{length}"))
                .unwrap_or_else(|_| HeaderValue::from_static("bytes */0")),
        );
        return r;
    }
    let (start, end) = match span {
        Span::Part(s, e) => (s, e),
        _ => (0, length.saturating_sub(1)),
    };
    let count = if length == 0 { 0 } else { end - start + 1 };
    if start > 0 && opened.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return not_found(id);
    }
    let chunks = futures_util::stream::unfold((opened, count), |(mut f, left)| async move {
        use tokio::io::AsyncReadExt;
        if left == 0 {
            return None;
        }
        let want = usize::try_from(left.min(64 * 1024)).unwrap_or(64 * 1024);
        let mut buf = vec![0u8; want];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)),
                    (f, left - n as u64),
                ))
            }
            Err(e) => Some((Err(e), (f, 0))),
        }
    });
    let mut r = Response::new(Body::from_stream(chunks));
    if matches!(span, Span::Part(..)) {
        *r.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(count));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Span::Part(s, e) = span
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {s}-{e}/{length}"))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    // The stored file of an id can be replaced: never serve a stale copy from a cache.
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    if inline {
        h.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("inline"),
        );
    } else {
        // The display name is free text: keep ASCII letters, digits and a few signs for the header.
        let ascii: String = meta
            .name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{ascii}\"")) {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

fn range_of(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers.get(header::RANGE).and_then(|v| v.to_str().ok())
}

/// `GET /media/{id}/file`: the stored file itself, as a download (`Content-Disposition:
/// attachment`, named after the display name), streamed from disk. Byte ranges are served.
pub(crate) async fn file(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    serve(&api, &id, range_of(&headers), false).await
}

/// `GET /media/{id}/play`: the same bytes as `file`, but `Content-Disposition: inline`, for
/// the dashboard's player (mpegts.js reads it with range requests so it can seek). Needs the
/// same session or token as every other `/api/v1` route.
pub(crate) async fn play(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    serve(&api, &id, range_of(&headers), true).await
}

// ---- upload ----------------------------------------------------------------------------

struct Refusal {
    status: StatusCode,
    code: &'static str,
    message: String,
}

fn refuse(status: StatusCode, code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        status,
        code,
        message: message.into(),
    }
}

fn io_refusal(e: &std::io::Error) -> Refusal {
    tracing::error!("media library: {e}");
    refuse(
        StatusCode::INTERNAL_SERVER_ERROR,
        "media_write_failed",
        "the file could not be stored in settings.data_dir",
    )
}

async fn head_of(path: &FsPath, max: usize) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let mut buf = Vec::new();
    (&mut file).take(max as u64).read_to_end(&mut buf).await?;
    Ok(buf)
}

/// Streams one multipart field into a temporary file, deciding by its first bytes what it is
/// and how large it may be. Returns the temporary file and the format.
async fn receive(
    library: &Library,
    field: &mut axum::extract::multipart::Field<'_>,
    max_video: u64,
) -> Result<(PathBuf, Format), Refusal> {
    let mut head: Vec<u8> = Vec::new();
    let mut state: Option<(Format, u64, tokio::fs::File, PathBuf)> = None;
    let mut total = 0u64;
    let result: Result<(), Refusal> = async {
        loop {
            let chunk = field.chunk().await.map_err(|e| {
                refuse(
                    StatusCode::BAD_REQUEST,
                    "bad_multipart",
                    format!("the upload could not be read: {e}"),
                )
            })?;
            let Some(chunk) = chunk else { break };
            total += chunk.len() as u64;
            if let Some((_, limit, file, _)) = state.as_mut() {
                if total > *limit {
                    return Err(too_large(*limit));
                }
                file.write_all(&chunk).await.map_err(|e| io_refusal(&e))?;
                continue;
            }
            head.extend_from_slice(&chunk);
            if head.len() >= sniff::HEAD {
                let (format, limit) = decide(&head, max_video)?;
                if total > limit {
                    return Err(too_large(limit));
                }
                library.ensure_dir().await.map_err(|e| io_refusal(&e))?;
                let temp = library.temp_path("in");
                let mut file = tokio::fs::File::create(&temp)
                    .await
                    .map_err(|e| io_refusal(&e))?;
                file.write_all(&head).await.map_err(|e| io_refusal(&e))?;
                state = Some((format, limit, file, temp));
            }
        }
        if state.is_none() {
            // Fewer bytes than the sniffer wants: too small to be any of the formats.
            let (format, limit) = decide(&head, max_video)?;
            if total > limit {
                return Err(too_large(limit));
            }
            library.ensure_dir().await.map_err(|e| io_refusal(&e))?;
            let temp = library.temp_path("in");
            let mut file = tokio::fs::File::create(&temp)
                .await
                .map_err(|e| io_refusal(&e))?;
            file.write_all(&head).await.map_err(|e| io_refusal(&e))?;
            state = Some((format, limit, file, temp));
        }
        if let Some((_, _, file, _)) = state.as_mut() {
            file.flush().await.map_err(|e| io_refusal(&e))?;
        }
        Ok(())
    }
    .await;
    match (result, state) {
        (Ok(()), Some((format, _, _, temp))) => Ok((temp, format)),
        (Err(r), state) => {
            if let Some((_, _, _, temp)) = state {
                let _ = tokio::fs::remove_file(temp).await;
            }
            Err(r)
        }
        (Ok(()), None) => Err(refuse(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_type",
            "the file is empty",
        )),
    }
}

fn too_large(limit: u64) -> Refusal {
    refuse(
        StatusCode::PAYLOAD_TOO_LARGE,
        "media_too_large",
        format!("the file is larger than {} MiB", limit / MIB),
    )
}

/// The format and the size limit of a file that starts with `head`.
fn decide(head: &[u8], max_video: u64) -> Result<(Format, u64), Refusal> {
    match sniff::sniff(head) {
        Some(f) if f.is_picture() => Ok((f, MAX_PICTURE_BYTES)),
        Some(f) => Ok((f, max_video)),
        None => Err(refuse(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_type",
            "the file is not a PNG or JPEG picture, or a TS or MP4 video",
        )),
    }
}

/// Checks the stored temp file, converts an MP4, and returns the record, the file to put in
/// place and a thumbnail when one could be made.
async fn finish(
    config: &Config,
    temp: &FsPath,
    format: Format,
    name: String,
) -> Result<(Meta, PathBuf, Option<Vec<u8>>), Refusal> {
    let ffmpeg = ffmpeg_of(config);
    let invalid = |m: &str| refuse(StatusCode::UNPROCESSABLE_ENTITY, "media_invalid", m);
    let id = lib::new_id().ok_or_else(|| {
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "media_write_failed",
            "no source of randomness for the file id",
        )
    })?;
    let mut meta = Meta {
        id,
        name,
        kind: if format.is_picture() {
            MediaKind::Picture
        } else {
            MediaKind::Video
        },
        // An MP4 is stored as a transport stream.
        format: if format == Format::Mp4 {
            "ts"
        } else {
            format.name()
        }
        .to_owned(),
        ext: format.extension().to_owned(),
        width: None,
        height: None,
        duration_s: None,
        created_ms: unix_ms(SystemTime::now()),
        video_codec: None,
        audio_codec: None,
        converted_from: None,
        parent: None,
        source: None,
        recipe: None,
        status: MediaStatus::Ready,
        error: None,
    };
    let mut place = temp.to_path_buf();
    let mut thumb = None;
    if format.is_picture() {
        let head = head_of(temp, 512 * 1024)
            .await
            .map_err(|e| io_refusal(&e))?;
        let (w, h) = sniff::picture_size(format, &head)
            .ok_or_else(|| invalid("the picture is damaged: its size cannot be read"))?;
        meta.width = Some(w);
        meta.height = Some(h);
        if let Some(ffmpeg) = &ffmpeg {
            // Making the thumbnail decodes the picture: a file that does not decode is refused.
            thumb = Some(
                tool::thumbnail(ffmpeg, temp, false)
                    .await
                    .map_err(|m| invalid(&format!("the picture cannot be decoded ({m})")))?,
            );
        }
        return Ok((meta, place, thumb));
    }
    if format == Format::Mp4 {
        let Some(ffmpeg) = &ffmpeg else {
            return Err(refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                "ffmpeg_missing",
                "an MP4 video is converted to a transport stream with ffmpeg, which was not found: \
                 upload a TS file, or install ffmpeg (or set settings.ffmpeg_path)",
            ));
        };
        let probe = tool::info(ffmpeg, temp).await.map_err(|m| invalid(&m))?;
        if !probe.has_video {
            return Err(invalid("the MP4 file has no video track"));
        }
        let converted = temp.with_extension("converted");
        if let Err(m) = tool::mp4_to_ts(ffmpeg, temp, &converted).await {
            let _ = tokio::fs::remove_file(&converted).await;
            return Err(invalid(&format!(
                "the MP4 cannot be converted to a transport stream ({m}); use H.264 or H.265 video with AAC or MP3 audio, or upload a TS file"
            )));
        }
        let _ = tokio::fs::remove_file(temp).await;
        meta.converted_from = Some("mp4".to_owned());
        place = converted;
    }
    let head = head_of(&place, 188 * 8).await.map_err(|e| io_refusal(&e))?;
    if !sniff::ts_looks_valid(&head) {
        return Err(invalid(
            "the file is not a transport stream (no sync bytes every 188 bytes)",
        ));
    }
    if let Some(ffmpeg) = &ffmpeg {
        let probe = tool::info(ffmpeg, &place).await.map_err(|m| invalid(&m))?;
        if !probe.has_video {
            return Err(invalid("the file has no video stream"));
        }
        meta.duration_s = probe.duration_s;
        meta.video_codec = probe.video_codec;
        meta.audio_codec = probe.audio_codec;
        if let Some((w, h)) = probe.size {
            meta.width = Some(w);
            meta.height = Some(h);
        }
        thumb = tool::thumbnail(ffmpeg, &place, true).await.ok();
    }
    Ok((meta, place, thumb))
}

/// Handles one file part: receive, check, put in place.
async fn store(
    library: &Library,
    config: &Config,
    field: &mut axum::extract::multipart::Field<'_>,
    name: String,
) -> Result<Meta, Refusal> {
    let (temp, format) = receive(library, field, max_video_bytes(config)).await?;
    let (meta, place, thumb) = match finish(config, &temp, format, name).await {
        Ok(v) => v,
        Err(r) => {
            let _ = tokio::fs::remove_file(&temp).await;
            let _ = tokio::fs::remove_file(temp.with_extension("converted")).await;
            return Err(r);
        }
    };
    let _one_at_a_time = LIBRARY.lock().await;
    let target = library.data_path(&meta);
    let placed = async {
        tokio::fs::rename(&place, &target).await?;
        if let Some(t) = &thumb {
            let _ = tokio::fs::write(library.thumb_path(&meta.id), t).await;
        }
        library.save_meta(&meta).await
    }
    .await;
    if let Err(e) = placed {
        let _ = tokio::fs::remove_file(&place).await;
        let _ = tokio::fs::remove_file(&target).await;
        let _ = tokio::fs::remove_file(library.thumb_path(&meta.id)).await;
        return Err(io_refusal(&e));
    }
    Ok(meta)
}

/// `POST /media`: `multipart/form-data` with one or more files (any field name). Each file is
/// recognised by its content; the answer lists what was stored and what was refused.
pub(crate) async fn upload(State(api): State<ApiState>, mut form: Multipart) -> Response {
    let (library, config) = library(&api);
    let mut uploaded: Vec<MediaFile> = Vec::new();
    let mut rejected: Vec<MediaRejected> = Vec::new();
    let mut statuses: Vec<StatusCode> = Vec::new();
    let mut seen = 0usize;
    loop {
        let mut field = match form.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                rejected.push(MediaRejected {
                    name: String::new(),
                    code: "bad_multipart".to_owned(),
                    message: format!("the upload could not be read: {e}"),
                });
                statuses.push(StatusCode::BAD_REQUEST);
                break;
            }
        };
        let Some(raw_name) = field.file_name().map(str::to_owned) else {
            continue;
        };
        seen += 1;
        let name = lib::clean_name(&raw_name);
        match store(&library, &config, &mut field, name.clone()).await {
            Ok(meta) => uploaded.push(to_file(&api, &library, &config, &meta, &[]).await),
            Err(r) => {
                statuses.push(r.status);
                rejected.push(MediaRejected {
                    name,
                    code: r.code.to_owned(),
                    message: r.message,
                });
            }
        }
    }
    if seen == 0 && rejected.is_empty() {
        return fail(
            StatusCode::BAD_REQUEST,
            "no_file",
            "send the files as multipart/form-data parts that have a file name",
            &[],
        );
    }
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: None,
            target: Some(
                uploaded
                    .iter()
                    .map(|f| f.id.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            detail: Some(serde_json::json!({
                "files": uploaded.iter().map(|f| serde_json::json!({
                    "id": f.id, "name": f.name, "kind": f.kind, "size_bytes": f.size_bytes,
                })).collect::<Vec<_>>(),
                "rejected": rejected.len(),
            })),
        });
    }
    if uploaded.is_empty() {
        // Nothing was stored: the answer is the failure of the first file.
        let status = statuses.first().copied().unwrap_or(StatusCode::BAD_REQUEST);
        let first = rejected.first();
        let details: Vec<ErrorDetail> = rejected
            .iter()
            .map(|r| ErrorDetail {
                path: r.name.clone(),
                message: r.message.clone(),
            })
            .collect();
        return fail(
            status,
            first.map_or("media_invalid", |r| r.code.as_str()),
            first.map_or("nothing was uploaded", |r| r.message.as_str()),
            &details,
        );
    }
    ok(&api, &MediaUploaded { uploaded, rejected })
}

/// `PUT /media/{id}/file`: replaces the stored file of an original with a new upload
/// (`multipart/form-data`, one file), keeping its id, display name and path, so every stream
/// that uses it keeps using it. The new file is checked like an upload and must be the same
/// kind and stored format (PNG for PNG, JPEG for JPEG, TS or MP4 for TS: the path of a file
/// ends in its format, and a stream refers to that path). It is refused while the original has
/// variants (`409 media_has_variants`): they were made from the old content, so delete or
/// make them again afterwards. A variant itself cannot be replaced (`409 media_is_variant`).
pub(crate) async fn replace(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    mut form: Multipart,
) -> Response {
    let (library, config) = library(&api);
    let Some(current) = library.get(&id).await else {
        return not_found(&id);
    };
    let blocked = |r: Refusal| fail(r.status, r.code, &r.message, &[]);
    if current.parent.is_some() {
        return blocked(refuse(
            StatusCode::CONFLICT,
            "media_is_variant",
            "a variant cannot be replaced: replace the original, or make the variant again",
        ));
    }
    let has_variants = |all: &[Meta]| all.iter().any(|m| m.parent.as_deref() == Some(id.as_str()));
    let variants_refusal = || {
        refuse(
            StatusCode::CONFLICT,
            "media_has_variants",
            "the file has variants made from the old content: delete them first, then replace the file",
        )
    };
    if has_variants(&library.list().await) {
        return blocked(variants_refusal());
    }
    let mut field = loop {
        match form.next_field().await {
            Ok(Some(f)) if f.file_name().is_some() => break f,
            Ok(Some(_)) => {}
            Ok(None) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "no_file",
                    "send the new file as a multipart/form-data part that has a file name",
                    &[],
                );
            }
            Err(e) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_multipart",
                    &format!("the upload could not be read: {e}"),
                    &[],
                );
            }
        }
    };
    let (temp, format) = match receive(&library, &mut field, max_video_bytes(&config)).await {
        Ok(v) => v,
        Err(r) => return blocked(r),
    };
    let cleanup = |temp: &FsPath| {
        let temp = temp.to_path_buf();
        async move {
            let _ = tokio::fs::remove_file(&temp).await;
            let _ = tokio::fs::remove_file(temp.with_extension("converted")).await;
        }
    };
    let (fresh, place, thumb) = match finish(&config, &temp, format, current.name.clone()).await {
        Ok(v) => v,
        Err(r) => {
            cleanup(&temp).await;
            return blocked(r);
        }
    };
    if fresh.kind != current.kind || fresh.ext != current.ext {
        cleanup(&temp).await;
        let _ = tokio::fs::remove_file(&place).await;
        let ext = |e: &str| match e {
            "png" => "PNG",
            "jpg" => "JPEG",
            _ => "TS or MP4",
        };
        return blocked(refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "media_format_mismatch",
            format!(
                "the file is stored as {}: send a {} file, or upload this one as a new file",
                ext(&current.ext),
                ext(&current.ext)
            ),
        ));
    }
    let _one_at_a_time = LIBRARY.lock().await;
    // Re-read under the lock: a variant may have been started, or the file deleted, meanwhile.
    let Some(mut meta) = library.get(&id).await else {
        let _ = tokio::fs::remove_file(&place).await;
        return not_found(&id);
    };
    if has_variants(&library.list().await) {
        let _ = tokio::fs::remove_file(&place).await;
        return blocked(variants_refusal());
    }
    let target = library.data_path(&meta);
    // The new file takes the place of the old one in one step: a stream that has the old file
    // open keeps reading it, and the next time it opens the path it gets the new one.
    if let Err(e) = tokio::fs::rename(&place, &target).await {
        let _ = tokio::fs::remove_file(&place).await;
        return blocked(io_refusal(&e));
    }
    match &thumb {
        Some(t) => {
            let _ = tokio::fs::write(library.thumb_path(&id), t).await;
        }
        None => {
            let _ = tokio::fs::remove_file(library.thumb_path(&id)).await;
        }
    }
    meta.width = fresh.width;
    meta.height = fresh.height;
    meta.duration_s = fresh.duration_s;
    meta.video_codec = fresh.video_codec;
    meta.audio_codec = fresh.audio_codec;
    meta.converted_from = fresh.converted_from;
    if let Err(e) = library.save_meta(&meta).await {
        return blocked(io_refusal(&e));
    }
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: None,
            target: Some(id.clone()),
            detail: Some(serde_json::json!({ "name": meta.name, "kind": meta.kind })),
        });
    }
    drop(_one_at_a_time);
    match detail(&api, &library, &config, &id).await {
        Some(file) => ok(&api, &file),
        None => not_found(&id),
    }
}

// ---- rename and delete -----------------------------------------------------------------

/// `PATCH /media/{id}`: changes the display name only; the stored file keeps its name.
pub(crate) async fn rename(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Result<Json<MediaRename>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "send {\"name\": \"...\"}",
            &[],
        );
    };
    let Some(name) = display_name(&body.name) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "the name must not be empty",
            &[],
        );
    };
    let (library, config) = library(&api);
    {
        let _one_at_a_time = LIBRARY.lock().await;
        let Some(mut meta) = library.get(&id).await else {
            return not_found(&id);
        };
        let old = std::mem::replace(&mut meta.name, name);
        if let Err(e) = library.save_meta(&meta).await {
            let r = io_refusal(&e);
            return fail(r.status, r.code, &r.message, &[]);
        }
        if let Some(request) = crate::audit::context::current() {
            request.set_hint(crate::audit::Hint {
                action: None,
                target: Some(id.clone()),
                detail: Some(serde_json::json!({ "from": old, "to": meta.name })),
            });
        }
    }
    match detail(&api, &library, &config, &id).await {
        Some(file) => ok(&api, &file),
        None => not_found(&id),
    }
}

fn use_detail(u: &crate::dto::MediaUse, what: &str) -> ErrorDetail {
    ErrorDetail {
        path: if u.stream.is_empty() {
            u.input.clone()
        } else {
            format!("streams.{}.{}", u.stream, u.input)
        },
        message: if u.input == lib::USE_GLOBAL_FALLBACK {
            format!("the global fallback uses {what}")
        } else if u.input == lib::USE_STREAM_FALLBACK {
            format!("the fallback of stream '{}' uses {what}", u.stream)
        } else {
            format!("input '{}' of stream '{}' uses {what}", u.input, u.stream)
        },
    }
}

/// `DELETE /media/{id}`: refused with 409 `media_in_use` while the config refers to the file
/// (an `image` or `file` input, a `backup.fallback`, the global fallback). There is no way
/// around it: the streams have to be changed first. An original goes together with all its
/// variants, so it is refused while it or any of its variants is in use. A variant that is
/// being made stops (ffmpeg is killed).
pub(crate) async fn delete(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let (library, config) = library(&api);
    let _one_at_a_time = LIBRARY.lock().await;
    if !valid_id(&id) {
        return not_found(&id);
    }
    let Some(meta) = library.get(&id).await else {
        return not_found(&id);
    };
    let children: Vec<Meta> = if meta.parent.is_none() {
        library
            .list()
            .await
            .into_iter()
            .filter(|m| m.parent.as_deref() == Some(id.as_str()))
            .collect()
    } else {
        Vec::new()
    };
    let own = lib::uses(&config, &library.data_path(&meta));
    let mut affected = own.clone();
    let mut details: Vec<ErrorDetail> = own.iter().map(|u| use_detail(u, "this file")).collect();
    for child in &children {
        let uses = lib::uses(&config, &library.data_path(child));
        let what = format!("its variant '{}'", child.name);
        details.extend(uses.iter().map(|u| use_detail(u, &what)));
        affected.extend(uses);
    }
    if !affected.is_empty() {
        let message = if own.is_empty() {
            format!(
                "a variant of the file is used by {}: remove it there first",
                lib::describe_uses(&affected)
            )
        } else {
            format!(
                "the file is used by {}: remove it there first",
                lib::describe_uses(&affected)
            )
        };
        return fail(StatusCode::CONFLICT, "media_in_use", &message, &details);
    }
    let jobs = api.media_variants();
    for child in &children {
        jobs.cancel(&child.id);
        let _ = tokio::fs::remove_file(variant::temp_path(&library, child)).await;
        if let Err(e) = library.remove(child).await {
            let r = io_refusal(&e);
            return fail(r.status, r.code, &r.message, &[]);
        }
    }
    jobs.cancel(&meta.id);
    let _ = tokio::fs::remove_file(variant::temp_path(&library, &meta)).await;
    if let Err(e) = library.remove(&meta).await {
        let r = io_refusal(&e);
        return fail(r.status, r.code, &r.message, &[]);
    }
    let variants: Vec<String> = children.iter().map(|c| c.id.clone()).collect();
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: None,
            target: Some(id.clone()),
            detail: Some(serde_json::json!({
                "name": meta.name,
                "variants": variants,
            })),
        });
    }
    ok(
        &api,
        &MediaDeleted {
            id,
            variants,
            affected: Vec::new(),
        },
    )
}

// ---- variants --------------------------------------------------------------------------

/// `POST /media/{id}/variants`: makes a variant of `{id}` with the recipe in the body (and an
/// optional `name`). 202 with the new item (`processing`); the same recipe on the same source
/// again is 200 with the existing variant, or, when that one failed, 202 with it started again
/// (the way to retry). A variant of a variant is made from that variant's file and belongs to
/// the original (the tree is flat).
pub(crate) async fn create_variant(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Result<Json<serde_json::Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let bad = |m: String| fail(StatusCode::BAD_REQUEST, "recipe_invalid", &m, &[]);
    let Ok(Json(serde_json::Value::Object(mut body))) = body else {
        return bad("send a recipe: {\"kind\": \"picture\", \"format\": \"jpeg\", ...} or {\"kind\": \"video\", \"video\": \"h264\", ...}, {\"kind\": \"picture_to_video\", \"video\": \"h264\", ...} or {\"kind\": \"video_to_picture\", \"format\": \"jpeg\", ...}".to_owned());
    };
    let name = match body.remove("name") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(n)) => match display_name(&n) {
            Some(n) => Some(n),
            None => return bad("the name must not be empty".to_owned()),
        },
        Some(_) => return bad("name must be text".to_owned()),
    };
    // The recipe either nested (`{"recipe": {...}, "name": ...}`) or flat with its `kind`.
    let recipe_value = match body.remove("recipe") {
        Some(nested) if body.is_empty() => nested,
        Some(_) => {
            return bad("send the recipe in \"recipe\" and nothing else but \"name\"".to_owned());
        }
        None => serde_json::Value::Object(body),
    };
    let recipe: MediaRecipe = match serde_json::from_value(recipe_value) {
        Ok(r) => r,
        Err(e) => return bad(format!("the recipe is not valid: {e}")),
    };
    let (library, config) = library(&api);
    let Some(source) = library.get(&id).await else {
        return not_found(&id);
    };
    if source.status != MediaStatus::Ready {
        return fail(
            StatusCode::CONFLICT,
            "media_not_ready",
            "the source is a variant that is not made yet (or failed)",
            &[],
        );
    }
    let recipe = match variant::normalize(&recipe, source.kind) {
        Ok(r) => r,
        Err(m) => return bad(m),
    };
    if let MediaRecipe::VideoToPicture(p) = &recipe
        && let Some(d) = source.duration_s
        && p.at_s > 0.0
        && p.at_s >= d
    {
        return bad(format!(
            "at_s is beyond the end of the video ({d:.1} s long)"
        ));
    }
    let Some(ffmpeg) = ffmpeg_of(&config) else {
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "ffmpeg_missing",
            "variants are made with ffmpeg, which was not found: install ffmpeg (or set settings.ffmpeg_path)",
            &[],
        );
    };
    let root = source.parent.clone().unwrap_or_else(|| source.id.clone());
    let src_path = library.data_path(&source);
    let source_bytes = tokio::fs::metadata(&src_path).await.map_or(0, |m| m.len());
    let jobs = api.media_variants();
    let (meta, token) = {
        let _one_at_a_time = LIBRARY.lock().await;
        let existing = library.list().await.into_iter().find(|m| {
            m.parent.as_deref() == Some(root.as_str())
                && m.source.as_deref() == Some(source.id.as_str())
                && m.recipe.as_ref() == Some(&recipe)
        });
        if let Some(found) = &existing
            && (found.status != MediaStatus::Failed || jobs.is_active(&found.id))
        {
            let found_id = found.id.clone();
            drop(_one_at_a_time);
            return match detail(&api, &library, &config, &found_id).await {
                Some(file) => ok(&api, &file),
                None => not_found(&found_id),
            };
        }
        let estimate = variant::estimate_bytes(&recipe, source_bytes, source.duration_s);
        if let Some((_, free)) = crate::sys::disk_usage(library.dir())
            && free < estimate.saturating_add(64 * MIB)
        {
            return fail(
                StatusCode::INSUFFICIENT_STORAGE,
                "insufficient_storage",
                &format!(
                    "there is not enough free space in settings.data_dir for the variant (about {} MiB needed)",
                    estimate / MIB + 64
                ),
                &[],
            );
        }
        let meta = match existing {
            Some(mut failed) => {
                failed.status = MediaStatus::Processing;
                failed.error = None;
                failed
            }
            None => {
                let Some(new_id) = lib::new_id() else {
                    return fail(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "media_write_failed",
                        "no source of randomness for the file id",
                        &[],
                    );
                };
                let (kind, format, ext) = variant::output_of(&recipe);
                Meta {
                    id: new_id,
                    name: name.clone().unwrap_or_else(|| {
                        lib::display_name(&format!(
                            "{} ({})",
                            source.name,
                            variant::summary(&recipe)
                        ))
                        .unwrap_or_else(|| "variant".to_owned())
                    }),
                    kind,
                    format: format.to_owned(),
                    ext: ext.to_owned(),
                    width: None,
                    height: None,
                    duration_s: None,
                    created_ms: unix_ms(SystemTime::now()),
                    video_codec: None,
                    audio_codec: None,
                    converted_from: None,
                    parent: Some(root.clone()),
                    source: Some(source.id.clone()),
                    recipe: Some(recipe.clone()),
                    status: MediaStatus::Processing,
                    error: None,
                }
            }
        };
        let Some(token) = jobs.register(&meta.id, api.cancel()) else {
            return fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "variant_queue_full",
                &format!(
                    "{} variants are waiting or being made: try again when some are done",
                    variant::MAX_ACTIVE
                ),
                &[],
            );
        };
        let saved = match library.ensure_dir().await {
            Ok(()) => library.save_meta(&meta).await,
            Err(e) => Err(e),
        };
        if let Err(e) = saved {
            jobs.release(&meta.id);
            let r = io_refusal(&e);
            return fail(r.status, r.code, &r.message, &[]);
        }
        (meta, token)
    };
    jobs.spawn(
        variant::Job {
            library: library.clone(),
            ffmpeg,
            src: src_path,
            meta: meta.clone(),
            max_bytes: match meta.kind {
                MediaKind::Picture => MAX_PICTURE_BYTES,
                MediaKind::Video => max_video_bytes(&config),
            },
            // A clip made of a picture has the length of the recipe; the progress follows it.
            duration_s: match &recipe {
                MediaRecipe::PictureToVideo(v) => Some(f64::from(v.duration_s)),
                _ => source.duration_s,
            },
        },
        token,
    );
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: None,
            target: Some(meta.id.clone()),
            detail: Some(serde_json::json!({
                "source": source.id,
                "parent": root,
                "name": meta.name,
                "recipe": meta.recipe,
            })),
        });
    }
    let mut response = match detail(&api, &library, &config, &meta.id).await {
        Some(file) => ok(&api, &file),
        None => return not_found(&meta.id),
    };
    *response.status_mut() = StatusCode::ACCEPTED;
    response
}
