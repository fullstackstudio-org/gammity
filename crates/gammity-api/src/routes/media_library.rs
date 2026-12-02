//! The media library routes (`/api/v1/media`): upload, list, thumbnail, rename, delete.
//!
//! Reading is for every dashboard role; uploading, renaming and deleting are operator actions
//! (see `auth::roles`). Nothing here writes the config: a stream refers to a file by its
//! absolute path, and deleting a file that streams use is refused unless `?force=true`.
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
use serde::Deserialize;
use tokio::io::AsyncWriteExt;

use crate::ApiState;
use crate::dto::{
    ErrorDetail, MediaDeleted, MediaFile, MediaKind, MediaLibrary, MediaLimits, MediaRejected,
    MediaRename, MediaUploaded,
};
use crate::media_library::sniff::{self, Format};
use crate::media_library::{
    self as lib, Library, MAX_PICTURE_BYTES, Meta, display_name, tool, valid_id,
};
use crate::router::{fail, ok};
use crate::session_stats::record::unix_ms;

/// Changes of the library run one at a time, so a delete never races with an upload that is
/// putting its file in place.
static LIBRARY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

async fn to_file(library: &Library, config: &Config, meta: &Meta) -> MediaFile {
    let path = library.data_path(meta);
    let size_bytes = tokio::fs::metadata(&path).await.map_or(0, |m| m.len());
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
        converted_from: meta.converted_from.clone(),
        thumbnail_url: format!("/api/v1/media/{}/thumbnail", meta.id),
        used_by: lib::uses(config, &path),
        path: path.to_string_lossy().into_owned(),
    }
}

/// `GET /media`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let (library, config) = library(&api);
    let mut items = Vec::new();
    for meta in library.list().await {
        items.push(to_file(&library, &config, &meta).await);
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

/// `GET /media/{id}`.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let (library, config) = library(&api);
    match library.get(&id).await {
        Some(meta) => ok(&api, &to_file(&library, &config, &meta).await),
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
        converted_from: None,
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
            Ok(meta) => uploaded.push(to_file(&library, &config, &meta).await),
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
            target: Some(id),
            detail: Some(serde_json::json!({ "from": old, "to": meta.name })),
        });
    }
    ok(&api, &to_file(&library, &config, &meta).await)
}

/// `?force` of `DELETE /media/{id}`.
#[derive(Debug, Deserialize)]
pub(crate) struct DeleteQuery {
    #[serde(default)]
    force: Option<String>,
}

/// `DELETE /media/{id}`: refused with 409 while a stream input uses the file, unless
/// `?force=true`; the answer then lists the inputs that lose their file.
pub(crate) async fn delete(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Response {
    let force = query
        .force
        .as_deref()
        .is_some_and(|v| matches!(v, "" | "1" | "true" | "yes"));
    let (library, config) = library(&api);
    let _one_at_a_time = LIBRARY.lock().await;
    if !valid_id(&id) {
        return not_found(&id);
    }
    let Some(meta) = library.get(&id).await else {
        return not_found(&id);
    };
    let affected = lib::uses(&config, &library.data_path(&meta));
    if !affected.is_empty() && !force {
        let details: Vec<ErrorDetail> = affected
            .iter()
            .map(|u| ErrorDetail {
                path: format!("streams.{}.inputs.{}", u.stream, u.input),
                message: format!(
                    "input '{}' of stream '{}' uses this file",
                    u.input, u.stream
                ),
            })
            .collect();
        return fail(
            StatusCode::CONFLICT,
            "media_in_use",
            &format!(
                "the file is used by {} stream input(s); pick another file for them first, or delete with ?force=true",
                affected.len()
            ),
            &details,
        );
    }
    if let Err(e) = library.remove(&meta).await {
        let r = io_refusal(&e);
        return fail(r.status, r.code, &r.message, &[]);
    }
    if let Some(request) = crate::audit::context::current() {
        request.set_hint(crate::audit::Hint {
            action: None,
            target: Some(id.clone()),
            detail: Some(serde_json::json!({
                "name": meta.name,
                "forced": force && !affected.is_empty(),
                "affected": affected,
            })),
        });
    }
    ok(&api, &MediaDeleted { id, affected })
}
