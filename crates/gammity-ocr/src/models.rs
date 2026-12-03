//! The OCR model files: where they live, where they come from and how they are checked.
//!
//! The models are the detection and recognition models of the ocrs project (ONNX format,
//! about 12 MB together, licensed CC-BY-SA 4.0 by their author). They are not part of the
//! gammity binary: `gammity models fetch` downloads the pinned files over HTTPS and checks
//! their SHA-256 before storing them in `<data_dir>/models/`.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// Subdirectory of `settings.data_dir` holding the model files.
pub const MODELS_DIR: &str = "models";

/// One model file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFile {
    /// What it does.
    pub role: &'static str,
    /// File name in the models directory.
    pub file: &'static str,
    /// Download URL (pinned to a revision).
    pub url: &'static str,
    /// SHA-256 of the file, lowercase hex.
    pub sha256: &'static str,
    /// Size in bytes.
    pub size: u64,
}

/// The detection model (finds words; used only when a subtitle's lines cannot be found
/// from its layout).
pub const DETECTION: ModelFile = ModelFile {
    role: "text detection",
    file: "text-detection-ssfbcj81.onnx",
    url: "https://huggingface.co/robertknight/ocrs/resolve/df0edd170279ab971b53e094c627255a87e1a503/text-detection-ssfbcj81.onnx",
    sha256: "c15df092060abe9417929b04eaf552b98946e15144036b3c83b09a3bf4d5d5a7",
    size: 2_518_158,
};

/// The recognition model (reads a line of text).
pub const RECOGNITION: ModelFile = ModelFile {
    role: "text recognition",
    file: "text-rec-checkpoint-s52qdbqt.onnx",
    url: "https://huggingface.co/robertknight/ocrs/resolve/df0edd170279ab971b53e094c627255a87e1a503/text-rec-checkpoint-s52qdbqt.onnx",
    sha256: "3774cdfe8ba082a17c181d5ab0698f3ff2fd0def07cd2b9134faec9b1a191919",
    size: 9_713_787,
};

/// Every model file.
pub const ALL: [ModelFile; 2] = [DETECTION, RECOGNITION];

/// The models directory under a data directory.
#[must_use]
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join(MODELS_DIR)
}

/// Errors of the model files.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    /// A file is missing.
    #[error("{0} is missing: run gammity models fetch")]
    Missing(PathBuf),
    /// A file has the wrong content.
    #[error("{path} has the wrong checksum (sha256 {got}); run gammity models fetch again")]
    Checksum {
        /// The file.
        path: PathBuf,
        /// Its SHA-256.
        got: String,
    },
    /// A file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// The error.
        source: std::io::Error,
    },
    /// A download failed.
    #[error("download of {url} failed: {reason}")]
    Download {
        /// The URL.
        url: String,
        /// Why.
        reason: String,
    },
    /// The model could not be loaded.
    #[error("{path} could not be loaded: {reason}")]
    Load {
        /// The file.
        path: PathBuf,
        /// Why.
        reason: String,
    },
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of `data` in lowercase hex.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// Reads a model file and checks its checksum.
///
/// # Errors
///
/// [`ModelError::Missing`], [`ModelError::Io`] or [`ModelError::Checksum`].
pub fn read_verified(dir: &Path, model: &ModelFile) -> Result<Vec<u8>, ModelError> {
    let path = dir.join(model.file);
    let mut data = Vec::with_capacity(usize::try_from(model.size).unwrap_or(0));
    match std::fs::File::open(&path) {
        Ok(mut f) => f.read_to_end(&mut data).map_err(|source| ModelError::Io {
            path: path.clone(),
            source,
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ModelError::Missing(path));
        }
        Err(source) => return Err(ModelError::Io { path, source }),
    };
    let got = sha256_hex(&data);
    if got != model.sha256 {
        return Err(ModelError::Checksum { path, got });
    }
    Ok(data)
}

/// Whether every model file is present (by size; the checksum is checked when loading).
#[must_use]
pub fn present(dir: &Path) -> bool {
    ALL.iter()
        .all(|m| std::fs::metadata(dir.join(m.file)).is_ok_and(|md| md.len() == m.size))
}

/// What [`fetch`] did with one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// Downloaded and stored.
    Downloaded(PathBuf),
    /// Already present with the right checksum.
    Present(PathBuf),
}

/// What [`fetch_with`] is about to do with one file, for progress output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Looking at the file on disk.
    Checking(ModelFile),
    /// Downloading it.
    Downloading(ModelFile),
}

/// Downloads every missing or damaged model file into `dir` (created when needed),
/// checking the pinned SHA-256 before a file is moved into place.
///
/// # Errors
///
/// The first file that could not be downloaded, verified or stored.
pub async fn fetch(dir: &Path) -> Result<Vec<Fetched>, ModelError> {
    fetch_with(dir, |_, _| {}).await
}

/// [`fetch`], calling `progress` before each file is looked at or downloaded and after it
/// is done (with what happened to it).
///
/// # Errors
///
/// The first file that could not be downloaded, verified or stored.
pub async fn fetch_with(
    dir: &Path,
    mut progress: impl FnMut(Step, Option<&Fetched>),
) -> Result<Vec<Fetched>, ModelError> {
    std::fs::create_dir_all(dir).map_err(|source| ModelError::Io {
        path: dir.to_owned(),
        source,
    })?;
    // Err means another component installed a provider first, which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent(concat!("gammity/", env!("CARGO_PKG_VERSION"), ""))
        .build()
        .map_err(|e| ModelError::Download {
            url: String::new(),
            reason: format!("cannot build the HTTP client: {e}"),
        })?;
    let mut out = Vec::new();
    for model in ALL {
        let path = dir.join(model.file);
        progress(Step::Checking(model), None);
        if read_verified(dir, &model).is_ok() {
            let done = Fetched::Present(path);
            progress(Step::Checking(model), Some(&done));
            out.push(done);
            continue;
        }
        progress(Step::Downloading(model), None);
        let fail = |reason: String| ModelError::Download {
            url: model.url.to_owned(),
            reason,
        };
        let response = client
            .get(model.url)
            .send()
            .await
            .map_err(|e| fail(e.to_string()))?;
        if !response.status().is_success() {
            return Err(fail(format!("HTTP {}", response.status())));
        }
        let data = response.bytes().await.map_err(|e| fail(e.to_string()))?;
        let got = sha256_hex(&data);
        if got != model.sha256 {
            return Err(fail(format!(
                "checksum mismatch: expected {}, got {got}",
                model.sha256
            )));
        }
        let tmp = dir.join(format!(".{}.part", model.file));
        let io = |source| ModelError::Io {
            path: path.clone(),
            source,
        };
        std::fs::write(&tmp, &data).map_err(io)?;
        std::fs::rename(&tmp, &path).map_err(io)?;
        let done = Fetched::Downloaded(path);
        progress(Step::Downloading(model), Some(&done));
        out.push(done);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_is_checked() {
        let dir = std::env::temp_dir().join(format!("gammity-ocr-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(matches!(
            read_verified(&dir, &RECOGNITION),
            Err(ModelError::Missing(_))
        ));
        std::fs::write(dir.join(RECOGNITION.file), b"not a model").unwrap();
        assert!(matches!(
            read_verified(&dir, &RECOGNITION),
            Err(ModelError::Checksum { .. })
        ));
        assert!(!present(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn urls_are_pinned_https() {
        for m in ALL {
            assert!(m.url.starts_with("https://"));
            assert!(m.url.contains(m.file));
            assert_eq!(m.sha256.len(), 64);
        }
    }
}
