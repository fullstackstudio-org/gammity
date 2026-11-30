//! Overlays (task 13.7, AD-62): logos and burned-in text, clock and subtitles.
//!
//! - [`plan`] decides, from the config, what each rendition gets and where it sits;
//! - [`render`] and [`plane`] draw text, clocks and subtitle bitmaps into tiles and turn them
//!   into DVB subtitle regions;
//! - [`subtitles`] reports the cues of the source;
//! - [`runtime`] runs the drawing off the stream workers, [`inject`] puts the finished planes
//!   into the stream ffmpeg reads, and `command::overlay` wires them into the filter graph.
//!
//! Why a plane travels as an in-band subtitle stream and not as an image file that ffmpeg
//! re-reads is in `docs/decisions/transcode-overlay.md`.

pub mod inject;
pub mod plan;
pub mod plane;
pub mod render;
pub mod runtime;
pub mod subtitles;

pub use inject::{Injector, Outbox, PageUpdate, PlaneSpec};
pub use plan::{OverlayError, OverlayPlan, PLANE_PID_BASE, plan};
pub use runtime::{Feed, OverlayState, Runtime, TextError};
