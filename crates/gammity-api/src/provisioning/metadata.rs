//! `stream.metadata`: the runner of the provisioning sources of type `metadata` (R3-6). It
//! never creates, disables or removes a stream.
//!
//! Not built yet: this module only exists so that the task that builds it has a file of its
//! own.

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the runner of the `metadata` sources (nothing yet).
pub fn start(_state: &ApiState, _cancel: CancellationToken) {}
