//! Provisioning: streams that follow an external list (docs/hooks-source-discover.md).
//!
//! `answer` turns the answer of a `source.discover` hook into a checked channel list,
//! `propose` turns (config, source, channels) into a proposal and applies it to a config
//! draft. Both are pure: no I/O, no clock, no global state.

pub mod answer;
pub mod propose;

#[cfg(test)]
mod tests;
