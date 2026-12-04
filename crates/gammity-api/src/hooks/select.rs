//! `input.select`: advice for the failover controller on which input of a stream to prefer or avoid, asked in a background task per stream (R3-3).
//!
//! Not built yet: this module only exists so that the task that builds it has a file of its
//! own. It serves `streams[].backup.select`.

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the background work of this hook point (nothing yet).
pub fn start(_state: &ApiState, _cancel: CancellationToken) {}
