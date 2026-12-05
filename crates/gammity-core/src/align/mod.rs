//! Cluster alignment, the part that runs inside a stream: the playout buffer.
//!
//! A stream with `align` gets one [`Playout`] at the end of its stream task, between the
//! stages and the stream bus. It holds the single program of the stream and sends every GOP
//! at the moment a [`Schedule`] names for its content, inside the window of this server (at
//! least the floor, at most the maximum after the live edge). Without a schedule it plays with
//! the floor. What it observes goes out as [`Facts`]: the state against the plan and samples
//! of the keyframes as they arrived, which the decider matches the timelines of the servers
//! with.
//!
//! This module knows nothing of clusters: the schedule comes in and the facts go out in the
//! local clock; the cluster code converts both.

pub mod budget;
pub mod facts;
pub mod playout;
pub mod sample;
pub mod schedule;
pub mod stream;

#[cfg(test)]
mod tests;

pub use budget::AlignBudget;
pub use facts::{AlignReason, AlignState, Facts, LiveEdge, PlayoutCounters, Sample};
pub use playout::{MIN_FLOOR, Playout, PlayoutSettings};
pub use schedule::{Anchor, Schedule};
pub use stream::{AlignConfig, AlignHandle, AlignStatus, StableHold};
