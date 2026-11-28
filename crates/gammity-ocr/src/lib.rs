//! OCR of DVB bitmap subtitles, in pure Rust: the ocrs engine on the rten runtime.
//!
//! - [`models`]: the model files (not embedded in the binary; `gammity models fetch`
//!   downloads them, pinned by SHA-256, into `<data_dir>/models/`).
//! - [`preprocess`]: subtitle regions into line images (ink extraction, line split,
//!   upscaling, dark text on white), with colour and screen row per line.
//! - [`engine`]: line images into text with the recognition model.
//! - [`accents`]: diacritics the ASCII-only model cannot read, restored from the picture.
//! - [`service`]: the bounded worker pool shared by all streams, the line cache and the
//!   per-track clients that never block the stream.

pub mod accents;
pub mod engine;
pub mod models;
pub mod preprocess;
pub mod service;

pub use models::ModelError;
pub use service::{OcrClient, OcrService, ServiceStats, TrackStats};
