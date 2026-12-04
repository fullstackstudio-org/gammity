//! Provisioning (`provisioning.sources[]`): a `source.discover` hook turns a provider's channel
//! list into a reviewable proposal of config changes, applied through the one mutation path
//! (AD-H22, AD-H23, AD-H30 of the hooks plan, rounds 2 and 3; docs/hooks-source-discover.md).
//!
//! - [`answer`]: turns the answer of a `source.discover` hook into a checked channel list.
//! - [`propose`]: turns (config, source, channels) into a proposal and applies it to a config
//!   draft. Both are pure: no I/O, no clock, no global state.
//! - `run`: the schedule, the last good answer on disk, review and automatic apply.

pub mod answer;
pub mod propose;

#[cfg(test)]
mod tests;

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the provisioning schedule of the running config. Nothing yet.
pub fn start(state: &ApiState, cancel: CancellationToken) {
    let _ = (state, cancel);
}
