//! Segmenting of streams for HLS (and later DASH and the JPEG preview), in memory.
//!
//! - [`Cutter`]: cuts the outgoing TS of a stream into [`Segment`]s on video keyframes (radio:
//!   on time), with PAT+PMT in front of every segment and discontinuity detection (AD-5).
//! - [`KeyframeGrabber`]: keeps the latest keyframe with a few pictures (PAT/PMT and the video
//!   PID only) for the JPEG preview, however long the GOP is.
//! - [`SegmentStore`]: the sliding window of finished segments (`window` + 2 margin), shared
//!   between the output task and the HTTP handlers.
//! - [`hls_playlist`]: renders the HLS media playlist for the window (TS and fMP4).
//! - [`Packager`] ([`cmaf`]): remuxes the TS segments to CMAF (fragmented MP4, one track
//!   per file) for DASH and HLS-fMP4 (AD-6), kept in a [`CmafStore`]; [`mpd`] renders the
//!   dynamic DASH manifest.
//!
//! - [`scte35`]: SCTE-35 ad markers (HLS `EXT-X-DATERANGE` / `EXT-X-CUE-*`, the DASH
//!   `EventStream`) and split points for the cutter.
//! - [`subtitles`]: teletext and CEA-608 subtitles as WebVTT segments (HLS) and WebVTT in
//!   fMP4 (DASH), cut along the media segments.
//!
//! No I/O and no disk: segments are zero-copy slices (`Bytes`) of the stream bus chunks.
//! The CMAF packager remuxes the same [`Segment`]s (same cut points, same discontinuity
//! flags), so DASH and HLS segments line up.
#![forbid(unsafe_code)]

pub mod cmaf;
pub mod cutter;
pub mod demux;
pub mod grab;
pub mod hls_playlist;
#[cfg(any(test, feature = "test-util"))]
pub mod mp4check;
pub mod mpd;
pub mod psi;
pub mod scte35;
pub mod store;
pub mod subtitles;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;

pub use cmaf::{
    CmafSegment, CmafStore, CmafStoreConfig, Packaged, Packager, PackagerConfig, PackagerResume,
};
pub use cutter::{Cutter, CutterConfig, PTS_HZ, Segment};
pub use grab::KeyframeGrabber;
pub use psi::{ProgramInfo, PsiTracker};
pub use store::{DEFAULT_MARGIN, SegmentStore, StoreConfig, StoredSegment};
