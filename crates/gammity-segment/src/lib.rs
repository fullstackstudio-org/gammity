//! Segmenting of streams for HLS (and later DASH and the JPEG preview), in memory.
//!
//! - [`Cutter`]: cuts the outgoing TS of a stream into [`Segment`]s on video keyframes (radio:
//!   on time), with PAT+PMT in front of every segment and discontinuity detection (AD-5).
//! - [`KeyframeGrabber`]: keeps the latest keyframe with a few pictures (PAT/PMT and the video
//!   PID only) for the JPEG preview, however long the GOP is.
//! - [`SegmentStore`]: the sliding window of finished segments (`window` + 2 margin), shared
//!   between the output task and the HTTP handlers.
//! - [`hls_playlist`]: renders the HLS media playlist for the window.
//!
//! No I/O and no disk: segments are zero-copy slices (`Bytes`) of the stream bus chunks.
//! Reuse: the DASH packager (phase 5) remuxes the same [`Segment`]s (same cut points, same
//! discontinuity flags).
#![forbid(unsafe_code)]

pub mod cutter;
pub mod grab;
pub mod hls_playlist;
pub mod psi;
pub mod store;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;

pub use cutter::{Cutter, CutterConfig, PTS_HZ, Segment};
pub use grab::KeyframeGrabber;
pub use psi::{ProgramInfo, PsiTracker};
pub use store::{DEFAULT_MARGIN, SegmentStore, StoreConfig, StoredSegment};
