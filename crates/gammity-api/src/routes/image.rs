//! The picture of a stream (`streams[].image`): shown by the dashboard where there is no
//! preview (radio, streams without a preview output, the mosaic).
//!
//! - `GET /streams/{id}/image` serves a local picture (a path in the config, relative paths
//!   resolved against `settings.data_dir`); for an `http(s)://` picture it redirects there.
//! - `POST /streams/{id}/image` (operator) takes the raw PNG or JPEG as the body (at most
//!   [`MAX_IMAGE_BYTES`]), stores it as `<data_dir>/images/<id>.png|.jpg` and sets `image` to
//!   `images/<id>.<ext>` in the config (revision required, like enable/disable).
//! - `DELETE /streams/{id}/image` (operator) removes `image` from the config and a picture
//!   this API stored.
//!
//! `settings.data_dir` defaults to `data` next to the config file; a relative `data_dir` is
//! resolved against the directory of the config file.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::path::{Path as FsPath, PathBuf};

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::MutationError;
use gammity_config::model::{Config, Stream};

use super::mutate;
use crate::ApiState;
use crate::dto::StreamWrite;
use crate::router::fail;

/// Largest picture accepted by the upload route and served by `GET`.
pub const MAX_IMAGE_BYTES: usize = 1024 * 1024;
/// Subdirectory of `settings.data_dir` for uploaded pictures.
const IMAGES_DIR: &str = "images";

/// Uploads run one at a time: each puts its file in place, commits the config and rolls the
/// file back when the commit fails, which must not interleave with another upload.
static UPLOADS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A file name next to `name` in `dir` that no other upload uses.
fn scratch_path(dir: &FsPath, name: &str, what: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(".{name}.{}.{n}.{what}", std::process::id()))
}

fn write_failed() -> Response {
    fail(
        StatusCode::INTERNAL_SERVER_ERROR,
        "image_write_failed",
        "the picture could not be stored in settings.data_dir",
        &[],
    )
}

/// The URL the dashboard loads the picture of `stream` from, if it has one.
#[must_use]
pub fn display_url(stream: &Stream) -> Option<String> {
    let image = stream.image.as_deref()?;
    if is_remote(image) {
        Some(image.to_owned())
    } else {
        Some(format!("/api/v1/streams/{}/image", stream.id))
    }
}

fn is_remote(image: &str) -> bool {
    image.starts_with("http://") || image.starts_with("https://")
}

/// `settings.data_dir`, resolved: relative to the directory of the config file.
#[must_use]
pub fn data_dir(config: &Config, config_path: &FsPath) -> PathBuf {
    let base = config_path
        .parent()
        .map_or_else(|| PathBuf::from("."), FsPath::to_path_buf);
    match config.settings.data_dir.as_deref() {
        Some(dir) if FsPath::new(dir).is_absolute() => PathBuf::from(dir),
        Some(dir) => base.join(dir),
        None => base.join("data"),
    }
}

/// The file of a local stream picture.
fn local_path(config: &Config, config_path: &FsPath, image: &str) -> PathBuf {
    let path = FsPath::new(image);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        data_dir(config, config_path).join(path)
    }
}

/// The picture type from its first bytes.
fn picture_type(data: &[u8]) -> Option<(&'static str, &'static str)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "png"))
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", "jpg"))
    } else {
        None
    }
}

fn stream_not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "stream_not_found",
        &format!("stream '{id}' does not exist"),
        &[],
    )
}

fn no_image(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "image_not_set",
        &format!("stream '{id}' has no picture"),
        &[],
    )
}

/// `GET /streams/{id}/image`.
pub(crate) async fn get(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let config = api.config().config();
    let Some(stream) = config.stream(&id) else {
        return stream_not_found(&id);
    };
    let Some(image) = stream.image.as_deref() else {
        return no_image(&id);
    };
    if is_remote(image) {
        let mut r = StatusCode::FOUND.into_response();
        if let Ok(v) = HeaderValue::from_str(image) {
            r.headers_mut().insert(header::LOCATION, v);
        }
        return r;
    }
    let path = local_path(&config, api.config().path(), image);
    let data = match read_limited(&path).await {
        Ok(Some(data)) => data,
        Ok(None) => {
            return fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "image_invalid",
                "the picture is not a PNG or JPEG file of at most 1 MiB",
                &[],
            );
        }
        Err(_) => {
            return fail(
                StatusCode::NOT_FOUND,
                "image_missing",
                "the picture file of the stream cannot be read",
                &[],
            );
        }
    };
    let Some((content_type, _)) = picture_type(&data) else {
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "image_invalid",
            "the picture is not a PNG or JPEG file",
            &[],
        );
    };
    let etag = format!("\"{:016x}\"", fnv(&data));
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        let mut r = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            r.headers_mut().insert(header::ETAG, v);
        }
        return r;
    }
    let mut r = Response::new(Body::from(data));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    r
}

/// Reads at most [`MAX_IMAGE_BYTES`]; `None` when the file is larger.
async fn read_limited(path: &FsPath) -> std::io::Result<Option<Vec<u8>>> {
    let meta = tokio::fs::metadata(path).await?;
    if !meta.is_file() {
        return Err(std::io::Error::other("not a file"));
    }
    if meta.len() > MAX_IMAGE_BYTES as u64 {
        return Ok(None);
    }
    let data = tokio::fs::read(path).await?;
    Ok((data.len() <= MAX_IMAGE_BYTES).then_some(data))
}

/// FNV-1a, for the ETag of a picture.
fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// `POST /streams/{id}/image`: the body is the picture.
pub(crate) async fn upload(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let revision = match mutate::revision_of(&headers, None) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if !api.config().is_writable() {
        return mutate::error_response(&MutationError::ReadOnly);
    }
    if body.len() > MAX_IMAGE_BYTES {
        return fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "image_too_large",
            "the picture is larger than 1 MiB",
            &[],
        );
    }
    let Some((_, ext)) = picture_type(&body) else {
        return fail(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "image_type",
            "send a PNG or JPEG picture as the request body",
            &[],
        );
    };
    let config = api.config().config();
    if config.stream(&id).is_none() {
        return stream_not_found(&id);
    }
    let dir = data_dir(&config, api.config().path()).join(IMAGES_DIR);
    let name = format!("{id}.{ext}");
    let target = dir.join(&name);
    let _one_at_a_time = UPLOADS.lock().await;
    let temp = scratch_path(&dir, &name, "upload");
    let written = async {
        tokio::fs::create_dir_all(&dir).await?;
        tokio::fs::write(&temp, &body).await
    }
    .await;
    if let Err(e) = written {
        tracing::error!(stream = %id, "cannot store the stream picture: {e}");
        let _ = tokio::fs::remove_file(&temp).await;
        return write_failed();
    }
    // The file goes in place before the config names it, so a committed config never points
    // to a picture that is not there; the previous file is kept to roll back to.
    let previous = scratch_path(&dir, &name, "previous");
    let had_previous = match tokio::fs::rename(&target, &previous).await {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            tracing::error!(stream = %id, "cannot store the stream picture: {e}");
            let _ = tokio::fs::remove_file(&temp).await;
            return write_failed();
        }
    };
    if let Err(e) = tokio::fs::rename(&temp, &target).await {
        tracing::error!(stream = %id, "cannot store the stream picture: {e}");
        let _ = tokio::fs::remove_file(&temp).await;
        if had_previous {
            let _ = tokio::fs::rename(&previous, &target).await;
        }
        return write_failed();
    }
    let value = format!("{IMAGES_DIR}/{name}");
    let target_id = id.clone();
    let response = mutate::run(
        &api,
        revision,
        move |config| {
            let stream = config
                .streams
                .iter_mut()
                .find(|s| s.id == target_id)
                .ok_or_else(|| {
                    MutationError::rejected(
                        404,
                        "stream_not_found",
                        format!("stream '{target_id}' does not exist"),
                    )
                })?;
            stream.image = Some(value);
            Ok(())
        },
        |revision| StreamWrite {
            id: id.clone(),
            revision: revision.short().to_owned(),
        },
    )
    .await;
    if response.status().is_success() {
        if had_previous {
            let _ = tokio::fs::remove_file(&previous).await;
        }
        // The other format of an earlier upload is no longer referenced.
        let other = if ext == "png" { "jpg" } else { "png" };
        let _ = tokio::fs::remove_file(dir.join(format!("{}.{other}", target_name(&target)))).await;
    } else {
        // The config did not change: put back what was there.
        let restored = if had_previous {
            tokio::fs::rename(&previous, &target).await
        } else {
            tokio::fs::remove_file(&target).await
        };
        if let Err(e) = restored {
            tracing::error!(stream = %id, "cannot restore the previous stream picture: {e}");
        }
    }
    response
}

fn target_name(target: &FsPath) -> String {
    target
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `DELETE /streams/{id}/image`.
pub(crate) async fn delete(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let revision = match mutate::revision_of(&headers, None) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let config = api.config().config();
    let Some(stream) = config.stream(&id) else {
        return stream_not_found(&id);
    };
    // Only a picture this API stored is deleted from disk; a file named by hand stays.
    let images = data_dir(&config, api.config().path()).join(IMAGES_DIR);
    let stored = stream
        .image
        .as_deref()
        .filter(|i| !is_remote(i))
        .map(|i| local_path(&config, api.config().path(), i))
        .filter(|p| p.parent() == Some(images.as_path()));
    let target_id = id.clone();
    let response = mutate::run(
        &api,
        revision,
        move |config| {
            let stream = config
                .streams
                .iter_mut()
                .find(|s| s.id == target_id)
                .ok_or_else(|| {
                    MutationError::rejected(
                        404,
                        "stream_not_found",
                        format!("stream '{target_id}' does not exist"),
                    )
                })?;
            stream.image = None;
            Ok(())
        },
        |revision| StreamWrite {
            id: id.clone(),
            revision: revision.short().to_owned(),
        },
    )
    .await;
    if response.status().is_success()
        && let Some(path) = stored
    {
        let _ = tokio::fs::remove_file(path).await;
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_defaults_next_to_the_config() {
        let mut config = Config::default();
        let file = FsPath::new("/etc/gammity/gammity.json");
        assert_eq!(data_dir(&config, file), PathBuf::from("/etc/gammity/data"));
        config.settings.data_dir = Some("state".into());
        assert_eq!(data_dir(&config, file), PathBuf::from("/etc/gammity/state"));
        config.settings.data_dir = Some("/var/lib/gammity".into());
        assert_eq!(data_dir(&config, file), PathBuf::from("/var/lib/gammity"));
        assert_eq!(
            local_path(&config, file, "images/a.png"),
            PathBuf::from("/var/lib/gammity/images/a.png")
        );
        assert_eq!(
            local_path(&config, file, "/srv/a.png"),
            PathBuf::from("/srv/a.png")
        );
    }

    #[test]
    fn picture_types() {
        assert_eq!(
            picture_type(b"\x89PNG\r\n\x1a\n..").map(|t| t.1),
            Some("png")
        );
        assert_eq!(
            picture_type(&[0xFF, 0xD8, 0xFF, 0xDB]).map(|t| t.1),
            Some("jpg")
        );
        assert_eq!(picture_type(b"<svg"), None);
    }
}
