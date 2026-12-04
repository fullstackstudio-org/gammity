//! `scte35.decide`: what a stream does with an ad break, asked once per break (R3-4).
//!
//! Not built yet: this module only exists so that the task that builds it has a file of its
//! own. It serves `streams[].processing.scte35.decide`.

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the background work of this hook point (nothing yet).
pub fn start(_state: &ApiState, _cancel: CancellationToken) {}
