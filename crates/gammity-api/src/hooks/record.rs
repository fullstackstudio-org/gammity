//! `record.done`: one event per finished recording unit, delivered through the notify class (R3-8).
//!
//! Not built yet: this module only exists so that the task that builds it has a file of its
//! own. It serves `record_done` endpoints.

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the background work of this hook point (nothing yet).
pub fn start(_state: &ApiState, _cancel: CancellationToken) {}
