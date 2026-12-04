//! `session.events`: the viewer sessions of every stream, delivered to the `session_events`
//! endpoints through the notify class (AD-H21 of the hooks plan, rounds 2 and 3).
//!
//! Filled in by the session events task.

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the delivery of session events to the `session_events` endpoints of the running
/// config. Nothing yet.
pub fn start(state: &ApiState, cancel: CancellationToken) {
    let _ = (state, cancel);
}
