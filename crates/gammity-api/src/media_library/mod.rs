//! The media library: pictures and videos uploaded for stream fallbacks, kept in
//! `<data_dir>/media/`. See `docs/media-library.md`.
//!
//! Every file is stored as `<id>.<ext>` (`m` and twelve random hex digits; `png`, `jpg` or
//! `ts`) next to a `<id>.json` with what is known about it (the display name, the size of a
//! picture, the length of a video) and, once made, a `<id>.thumb.jpg`. A name or path of the
//! client never reaches the file system: the only thing a request can name is an id, and ids
//! are checked against that exact shape ([`valid_id`]).
//!
//! The config refers to a file by its absolute path (`path` of an `image` or `file` input), so
//! nothing in the config model or the lowering changes; [`uses`] finds the inputs that name a
//! file.

pub mod sniff;
pub mod tool;
pub mod variant;

use std::path::{Component, Path, PathBuf};

use gammity_config::model::{Config, Fallback, Input};
use serde::{Deserialize, Serialize};

use crate::dto::{MediaKind, MediaRecipe, MediaStatus, MediaUse};

/// Changes of the library run one at a time, so a delete never races with an upload or a
/// variant job that is putting its file in place.
pub(crate) static LIBRARY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Largest picture, like the picture input.
pub const MAX_PICTURE_BYTES: u64 = 16 * 1024 * 1024;
/// The directory below `data_dir`.
const DIR: &str = "media";
/// Longest display name, in characters.
const MAX_NAME: usize = 120;

/// What is kept about a file next to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    /// The id.
    pub id: String,
    /// The display name.
    pub name: String,
    /// Picture or video.
    pub kind: MediaKind,
    /// `png`, `jpeg` or `ts`.
    pub format: String,
    /// The extension of the stored file.
    pub ext: String,
    /// Picture width.
    #[serde(default)]
    pub width: Option<u32>,
    /// Picture height.
    #[serde(default)]
    pub height: Option<u32>,
    /// Video length in seconds.
    #[serde(default)]
    pub duration_s: Option<f64>,
    /// Upload time.
    pub created_ms: i64,
    /// Codec of the first video stream, in ffmpeg's name (`h264`); needs ffmpeg to be known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    /// Codec of the first audio stream, in ffmpeg's name (`aac`); `None` without audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
    /// The format an upload was converted from.
    #[serde(default)]
    pub converted_from: Option<String>,
    /// Of a variant: the original it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Of a variant: the file it was made from (the original or another variant of it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Of a variant: how it is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<MediaRecipe>,
    /// Ready, processing or failed (an upload is always ready).
    #[serde(default)]
    pub status: MediaStatus,
    /// Why making the variant failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Whether `id` has the shape of a library id: `m` and twelve lowercase hex digits.
#[must_use]
pub fn valid_id(id: &str) -> bool {
    id.len() == 13
        && id.starts_with('m')
        && id[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A new id, or `None` without a source of randomness.
#[must_use]
pub fn new_id() -> Option<String> {
    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes).ok()?;
    let mut id = String::from("m");
    for b in bytes {
        id.push_str(&format!("{b:02x}"));
    }
    Some(id)
}

/// The display name of an uploaded file: the last part of what the client sent, without
/// control characters, at most [`MAX_NAME`] characters; `untitled` when nothing is left.
#[must_use]
pub fn clean_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    display_name(last).unwrap_or_else(|| "untitled".to_owned())
}

/// A display name from text: without control characters, trimmed, at most [`MAX_NAME`]
/// characters; `None` when nothing is left.
#[must_use]
pub fn display_name(raw: &str) -> Option<String> {
    let text: String = raw.chars().filter(|c| !c.is_control()).collect();
    let text: String = text.trim().chars().take(MAX_NAME).collect();
    let text = text.trim().to_owned();
    (!text.is_empty() && text != "." && text != "..").then_some(text)
}

/// The library of one node.
#[derive(Debug, Clone)]
pub struct Library {
    dir: PathBuf,
}

impl Library {
    /// The library below the `data_dir` of `config`.
    #[must_use]
    pub fn of(config: &Config, config_path: &Path) -> Self {
        let dir = gammity_config::data_dir(config, config_path).join(DIR);
        Self {
            dir: std::path::absolute(&dir).unwrap_or(dir),
        }
    }

    /// The directory (absolute).
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The stored file.
    #[must_use]
    pub fn data_path(&self, meta: &Meta) -> PathBuf {
        self.dir.join(format!("{}.{}", meta.id, meta.ext))
    }

    /// The thumbnail file of an id.
    #[must_use]
    pub fn thumb_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.thumb.jpg"))
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// A name for a file that is being written; dot files are never listed.
    #[must_use]
    pub fn temp_path(&self, tag: &str) -> PathBuf {
        let mut n = [0u8; 6];
        let _ = getrandom::fill(&mut n);
        let hex: String = n.iter().map(|b| format!("{b:02x}")).collect();
        self.dir.join(format!(".upload-{tag}-{hex}"))
    }

    /// Creates the directory.
    pub async fn ensure_dir(&self) -> std::io::Result<()> {
        tokio::fs::create_dir_all(&self.dir).await
    }

    /// One file's record, if the id is valid and the file exists.
    pub async fn get(&self, id: &str) -> Option<Meta> {
        if !valid_id(id) {
            return None;
        }
        let text = tokio::fs::read(self.meta_path(id)).await.ok()?;
        let meta: Meta = serde_json::from_slice(&text).ok()?;
        if meta.id != id || !matches!(meta.ext.as_str(), "png" | "jpg" | "ts") {
            return None;
        }
        if meta.parent.as_deref().is_some_and(|p| !valid_id(p))
            || meta.source.as_deref().is_some_and(|p| !valid_id(p))
        {
            return None;
        }
        if meta.status != MediaStatus::Ready {
            // A variant that is being made (or failed) has no file yet.
            return Some(meta);
        }
        tokio::fs::metadata(self.data_path(&meta))
            .await
            .ok()
            .filter(std::fs::Metadata::is_file)?;
        Some(meta)
    }

    /// Every file, newest first.
    pub async fn list(&self) -> Vec<Meta> {
        let mut out = Vec::new();
        let Ok(mut dir) = tokio::fs::read_dir(&self.dir).await else {
            return out;
        };
        while let Ok(Some(entry)) = dir.next_entry().await {
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
                continue;
            };
            if let Some(meta) = self.get(id).await {
                out.push(meta);
            }
        }
        out.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then(a.id.cmp(&b.id)));
        out
    }

    /// Writes the record (replacing the old one in one step).
    pub async fn save_meta(&self, meta: &Meta) -> std::io::Result<()> {
        let temp = self.temp_path("meta");
        let body = serde_json::to_vec_pretty(meta).map_err(std::io::Error::other)?;
        tokio::fs::write(&temp, body).await?;
        if let Err(e) = tokio::fs::rename(&temp, self.meta_path(&meta.id)).await {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(e);
        }
        Ok(())
    }

    /// Removes the file, its record and its thumbnail (the record last, so a failed removal
    /// leaves the file listed).
    pub async fn remove(&self, meta: &Meta) -> std::io::Result<()> {
        match tokio::fs::remove_file(self.data_path(meta)).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let _ = tokio::fs::remove_file(self.thumb_path(&meta.id)).await;
        tokio::fs::remove_file(self.meta_path(&meta.id)).await
    }
}

/// `path` as an absolute path with `.` and `..` resolved by text (no file system access).
fn lexical(path: &str) -> Option<PathBuf> {
    let abs = std::path::absolute(path).ok()?;
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    Some(out)
}

/// The `input` of a [`MediaUse`] that is the `streams[].backup.fallback` of its stream.
pub const USE_STREAM_FALLBACK: &str = "backup.fallback";
/// The `input` of a [`MediaUse`] that is `settings.failover.fallback`; its `stream` is empty
/// because every stream without a fallback of its own sends it.
pub const USE_GLOBAL_FALLBACK: &str = "settings.failover.fallback";

/// The path of the file a fallback sends, when it is a picture or a clip.
fn fallback_path(fallback: &Fallback) -> Option<&str> {
    match fallback {
        Fallback::Image(i) => i.path.as_deref(),
        Fallback::File(f) => Some(f.path.as_str()),
        _ => None,
    }
}

/// Where the config uses the file at `file`: an `image` or `file` input of a stream (`input` is
/// its id), the `backup.fallback` of a stream ([`USE_STREAM_FALLBACK`]) and the global
/// fallback ([`USE_GLOBAL_FALLBACK`], with an empty `stream`).
#[must_use]
pub fn uses(config: &Config, file: &Path) -> Vec<MediaUse> {
    let Some(file) = lexical(&file.to_string_lossy()) else {
        return Vec::new();
    };
    let same = |path: Option<&str>| path.and_then(lexical).is_some_and(|p| p == file);
    let mut out = Vec::new();
    if config
        .settings
        .failover
        .fallback
        .as_ref()
        .is_some_and(|f| same(fallback_path(f)))
    {
        out.push(MediaUse {
            stream: String::new(),
            input: USE_GLOBAL_FALLBACK.to_owned(),
        });
    }
    for stream in &config.streams {
        for input in &stream.inputs {
            let path = match input {
                Input::Image(i) => i.path.as_deref(),
                Input::File(i) => Some(i.path.as_str()),
                _ => None,
            };
            if same(path) {
                out.push(MediaUse {
                    stream: stream.id.clone(),
                    input: input.id().to_owned(),
                });
            }
        }
        if stream
            .backup
            .fallback
            .as_ref()
            .is_some_and(|f| same(fallback_path(f)))
        {
            out.push(MediaUse {
                stream: stream.id.clone(),
                input: USE_STREAM_FALLBACK.to_owned(),
            });
        }
    }
    out
}

/// A sentence that names where `uses` are, for a refusal: `stream 'a', stream 'b' and the
/// global fallback`.
#[must_use]
pub fn describe_uses(uses: &[MediaUse]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for u in uses {
        let part = if u.input == USE_GLOBAL_FALLBACK {
            "the global fallback".to_owned()
        } else {
            format!("stream '{}'", u.stream)
        };
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    match parts.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_generated_ids_are_valid() {
        assert!(valid_id("m0123456789ab"));
        for bad in [
            "",
            "m0123456789a",
            "m0123456789abc",
            "M0123456789ab",
            "m0123456789ag",
            "../etc/passwd",
            "m01234567/9ab",
            "m0123456789a.",
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(valid_id(&new_id().unwrap()));
    }

    #[test]
    fn names_lose_paths_and_control_characters() {
        assert_eq!(clean_name("../../etc/passwd"), "passwd");
        assert_eq!(clean_name("C:\\temp\\slate.png"), "slate.png");
        assert_eq!(clean_name("a\u{0}b\nc.ts"), "abc.ts");
        assert_eq!(clean_name("  "), "untitled");
        assert_eq!(clean_name(".."), "untitled");
        assert_eq!(clean_name(&"x".repeat(500)).chars().count(), MAX_NAME);
    }

    #[test]
    fn uses_find_inputs_stream_fallbacks_and_the_global_fallback() {
        let config = gammity_config::load::parse_str(
            r#"{
              "version": 1,
              "settings": { "failover": { "fallback": { "image": { "path": "/d/media/mgl.png" } } } },
              "streams": [
                { "id": "a", "inputs": [
                    { "type": "file", "id": "main", "path": "/x/in.ts" },
                    { "type": "image", "id": "fallback", "path": "/d/media/mone.png" } ],
                  "outputs": [{ "type": "http_ts", "id": "h" }] },
                { "id": "b", "inputs": [{ "type": "file", "id": "main", "path": "/x/in.ts" }],
                  "backup": { "fallback": { "file": { "path": "/d/media/../media/mclip.ts" } } },
                  "outputs": [{ "type": "http_ts", "id": "h" }] }
              ]
            }"#,
        )
        .unwrap();
        let of = |p: &str| uses(&config, Path::new(p));
        assert_eq!(
            of("/d/media/mone.png"),
            [MediaUse {
                stream: "a".into(),
                input: "fallback".into()
            }]
        );
        assert_eq!(
            of("/d/media/mclip.ts"),
            [MediaUse {
                stream: "b".into(),
                input: USE_STREAM_FALLBACK.into()
            }]
        );
        let global = of("/d/media/mgl.png");
        assert_eq!(global.len(), 1);
        assert_eq!(global[0].input, USE_GLOBAL_FALLBACK);
        assert_eq!(describe_uses(&global), "the global fallback");
        assert!(of("/d/media/unused.png").is_empty());
        let two = [
            MediaUse {
                stream: "a".into(),
                input: "x".into(),
            },
            MediaUse {
                stream: "a".into(),
                input: "y".into(),
            },
            MediaUse {
                stream: "b".into(),
                input: "z".into(),
            },
        ];
        assert_eq!(describe_uses(&two), "stream 'a' and stream 'b'");
    }

    #[test]
    fn paths_compare_by_text() {
        assert_eq!(lexical("/a/b/../c/./d"), Some(PathBuf::from("/a/c/d")));
    }
}
