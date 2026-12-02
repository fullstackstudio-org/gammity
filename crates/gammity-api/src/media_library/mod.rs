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

use std::path::{Component, Path, PathBuf};

use gammity_config::model::{Config, Input};
use serde::{Deserialize, Serialize};

use crate::dto::{MediaKind, MediaUse};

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
    /// The format an upload was converted from.
    #[serde(default)]
    pub converted_from: Option<String>,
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

/// The inputs of the config that use the file at `file`: an `image` input with this `path`, or
/// a `file` input with it.
#[must_use]
pub fn uses(config: &Config, file: &Path) -> Vec<MediaUse> {
    let Some(file) = lexical(&file.to_string_lossy()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for stream in &config.streams {
        for input in &stream.inputs {
            let path = match input {
                Input::Image(i) => i.path.as_deref(),
                Input::File(i) => Some(i.path.as_str()),
                _ => None,
            };
            if path.and_then(lexical).is_some_and(|p| p == file) {
                out.push(MediaUse {
                    stream: stream.id.clone(),
                    input: input.id().to_owned(),
                });
            }
        }
    }
    out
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
    fn paths_compare_by_text() {
        assert_eq!(lexical("/a/b/../c/./d"), Some(PathBuf::from("/a/c/d")));
    }
}
