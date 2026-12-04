//! Provisioning (`provisioning.sources[]`): a `source.discover` hook turns a provider's channel
//! list into a reviewable proposal of config changes, applied through the one mutation path
//! (AD-H22, AD-H23, AD-H30 of the hooks plan, rounds 2 and 3).
//!
//! - `answer`: parse and check a hook answer.
//! - `propose`: pure: (config, source, answer) to a proposal.
//! - `run`: the schedule, the last good answer on disk, review and automatic apply.

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the provisioning schedule of the running config. Nothing yet.
pub fn start(state: &ApiState, cancel: CancellationToken) {
    let _ = (state, cancel);
}
