//! Provisioning (`provisioning.sources[]`): a `source.discover` hook turns a provider's channel
//! list into a reviewable proposal of config changes, applied through the one mutation path
//! (AD-H22, AD-H23, AD-H30 of the hooks plan, rounds 2 and 3; docs/hooks-source-discover.md).
//!
//! - [`answer`]: turns the answer of a `source.discover` hook into a checked channel list.
//! - [`propose`]: turns (config, source, channels) into a proposal and applies it to a config
//!   draft. Both are pure: no I/O, no clock, no global state.
//! - [`metadata`]: the sources of type `metadata` (`stream.metadata`): their answer, their
//!   `update`-only proposal and their precedence over `discover` sources.
//! - [`run`]: the schedule, the last good answer on disk, the proposals, review and
//!   automatic apply, for both source types.
//!
//! A source that leaves the config stops managing its streams: they keep their `provisioned`
//! marker (the config check warns that nothing keeps them in step) and stay as they are; the
//! last good answer of the source is removed.

pub mod answer;
pub mod metadata;
pub mod propose;
pub mod run;

#[cfg(test)]
mod tests;

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the provisioning runner of the running config (once per process; every task ends
/// with `cancel`).
pub fn start(state: &ApiState, cancel: CancellationToken) {
    run::start(state, cancel);
}
